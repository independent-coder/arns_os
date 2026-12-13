use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use embedded_io::{ErrorType, Read as IoRead, Write as IoWrite};
use embedded_tls::blocking::{
    Aes128GcmSha256, NoVerify, TlsConfig, TlsConnection, TlsContext,
};
use rand_core::{CryptoRng, RngCore};

use crate::net::{
    dns_resolve, handle_arp, nic_is_present, nic_recv, send_tcp_segment, ETHERTYPE_ARP,
    ETHERTYPE_IPV4, IP_PROTO_TCP,
};
use crate::vga_buffer::{self, Color};
use crate::{interrupts, print, println, ramfs};

#[derive(Debug)]
struct TcpIoError;

impl embedded_io::Error for TcpIoError {
    fn kind(&self) -> embedded_io::ErrorKind {
        embedded_io::ErrorKind::Other
    }
}

struct TcpStream {
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    rx_buf: VecDeque<u8>,
    closed: bool,
}

impl TcpStream {
    fn connect(dst_ip: [u8; 4], dst_port: u16) -> Option<Self> {
        let tsc = unsafe { core::arch::x86_64::_rdtsc() };
        let src_port: u16 = 49152 + ((tsc as u16) % 15000);
        let mut seq: u32 = 0x1337_0000 ^ (tsc as u32);

        if !send_tcp_segment(dst_ip, src_port, dst_port, seq, 0, 0x02, &[]) {
            return None;
        }

        let mut buf = [0u8; 2048];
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
                    return None;
                }
                if (flags & 0x12) == 0x12 {
                    let peer_seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
                    seq = seq.wrapping_add(1);
                    let ack = peer_seq.wrapping_add(1);
                    let _ = send_tcp_segment(dst_ip, src_port, dst_port, seq, ack, 0x10, &[]);
                    return Some(Self {
                        dst_ip,
                        src_port,
                        dst_port,
                        seq,
                        ack,
                        rx_buf: VecDeque::new(),
                        closed: false,
                    });
                }
            } else {
                x86_64::instructions::hlt();
            }
        }
        None
    }

    fn poll_rx_once(&mut self) -> bool {
        let mut buf = [0u8; 2048];
        let Some(len) = nic_recv(&mut buf) else {
            return false;
        };
        if len < 14 {
            return true;
        }
        let et = u16::from_be_bytes([buf[12], buf[13]]);
        if et == ETHERTYPE_ARP {
            handle_arp(&buf[14..len]);
            return true;
        }
        if et != ETHERTYPE_IPV4 || len < 14 + 20 {
            return true;
        }
        let ip_hdr = &buf[14..len];
        let ihl = ((ip_hdr[0] & 0x0F) as usize) * 4;
        let ip_total_len = u16::from_be_bytes([ip_hdr[2], ip_hdr[3]]) as usize;
        let ip_end = ip_total_len.min(ip_hdr.len());
        if ip_hdr[9] != IP_PROTO_TCP || ip_end < ihl + 20 {
            return true;
        }
        let src_ip = [ip_hdr[12], ip_hdr[13], ip_hdr[14], ip_hdr[15]];
        if src_ip != self.dst_ip {
            return true;
        }
        let tcp = &ip_hdr[ihl..ip_end];
        let rx_sport = u16::from_be_bytes([tcp[0], tcp[1]]);
        let rx_dport = u16::from_be_bytes([tcp[2], tcp[3]]);
        if rx_sport != self.dst_port || rx_dport != self.src_port {
            return true;
        }
        let data_off = ((tcp[12] >> 4) as usize) * 4;
        if data_off > tcp.len() {
            return true;
        }
        let seg_seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
        let flags = tcp[13];
        let payload = &tcp[data_off..];

        if !payload.is_empty() {
            if seg_seq == self.ack {
                self.rx_buf.extend(payload.iter().copied());
                self.ack = self.ack.wrapping_add(payload.len() as u32);
            }
            // Send ACK (or dup-ACK on out-of-order segment to trigger Fast Retransmit)
            let _ = send_tcp_segment(
                self.dst_ip,
                self.src_port,
                self.dst_port,
                self.seq,
                self.ack,
                0x10,
                &[],
            );
        }

        if (flags & 0x01) != 0 {
            self.ack = self.ack.wrapping_add(1);
            self.closed = true;
            let _ = send_tcp_segment(
                self.dst_ip,
                self.src_port,
                self.dst_port,
                self.seq,
                self.ack,
                0x11,
                &[],
            );
        }
        if (flags & 0x04) != 0 {
            self.closed = true;
        }
        true
    }
}

impl ErrorType for TcpStream {
    type Error = TcpIoError;
}

impl IoRead for TcpStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        if buf.is_empty() {
            return Ok(0);
        }
        let start = interrupts::ticks();
        let mut idle_spins = 0u32;
        while self.rx_buf.is_empty() && !self.closed {
            if self.poll_rx_once() {
                idle_spins = 0;
                // Drain queued packets immediately to maximize throughput & avoid RX ring overflow
                while self.rx_buf.len() < 32768 && self.poll_rx_once() {}
            } else {
                if interrupts::ticks().wrapping_sub(start) >= 300 {
                    break;
                }
                idle_spins += 1;
                if idle_spins < 20_000 {
                    core::hint::spin_loop();
                } else {
                    idle_spins = 0;
                    x86_64::instructions::hlt();
                }
            }
        }
        let mut n = 0;
        while n < buf.len() {
            if let Some(b) = self.rx_buf.pop_front() {
                buf[n] = b;
                n += 1;
            } else {
                break;
            }
        }
        Ok(n)
    }
}

impl IoWrite for TcpStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        if self.closed {
            return Err(TcpIoError);
        }
        let mut sent = 0;
        while sent < buf.len() {
            let chunk_len = (buf.len() - sent).min(1400);
            let chunk = &buf[sent..sent + chunk_len];
            if !send_tcp_segment(
                self.dst_ip,
                self.src_port,
                self.dst_port,
                self.seq,
                self.ack,
                0x18,
                chunk,
            ) {
                return Err(TcpIoError);
            }
            self.seq = self.seq.wrapping_add(chunk_len as u32);
            sent += chunk_len;
            while self.poll_rx_once() {}
        }
        Ok(sent)
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct TlsRng {
    state: u64,
}

impl TlsRng {
    fn new() -> Self {
        let tsc = unsafe { core::arch::x86_64::_rdtsc() };
        let dt = crate::rtc::read_datetime();
        let seed = tsc
            ^ ((interrupts::ticks() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
            ^ ((dt.second as u64) << 40)
            ^ ((dt.minute as u64) << 32)
            ^ 0xD1B5_4A32_D192_ED03;
        Self { state: seed | 1 }
    }
}

impl RngCore for TlsRng {
    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }

    fn next_u64(&mut self) -> u64 {
        let jitter = unsafe { core::arch::x86_64::_rdtsc() };
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15) ^ jitter;
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        let mut i = 0;
        while i < dest.len() {
            let v = self.next_u64().to_le_bytes();
            let take = (dest.len() - i).min(8);
            dest[i..i + take].copy_from_slice(&v[..take]);
            i += take;
        }
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl CryptoRng for TlsRng {}

struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(input: &str, explicit_path: Option<&str>) -> Option<ParsedUrl> {
    let (https, rest) = if let Some(r) = input.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = input.strip_prefix("http://") {
        (false, r)
    } else {
        (false, input)
    };

    let (host_port, url_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };

    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (host_port, if https { 443 } else { 80 }),
    };

    if host.is_empty() {
        return None;
    }

    let path = match explicit_path {
        Some(p) if !p.is_empty() => p.to_string(),
        _ => url_path.to_string(),
    };

    Some(ParsedUrl {
        https,
        host: host.to_string(),
        port,
        path,
    })
}

fn fetch_once(url: &ParsedUrl) -> Option<Vec<u8>> {
    let Some(dst_ip) = dns_resolve(&url.host) else {
        println!("HTTP: DNS lookup failed for '{}'.", url.host);
        return None;
    };

    let proto_label = if url.https { "HTTPS/TLS1.3" } else { "HTTP" };
    println!(
        "{}: Connecting to {} ({}.{}.{}.{}:{})...",
        proto_label, url.host, dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3], url.port
    );

    let Some(mut stream) = TcpStream::connect(dst_ip, url.port) else {
        println!("{}: TCP connection failed.", proto_label);
        return None;
    };

    let req = format!(
        concat!("GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: ArnsOS/", env!("CARGO_PKG_VERSION"), "\r\nAccept: */*\r\nConnection: close\r\n\r\n"),
        url.path, url.host
    );

    let mut response = Vec::new();
    let max_bytes = 4 * 1024 * 1024;
    let mut chunk = [0u8; 2048];
    let dl_start = interrupts::ticks();
    let mut last_ui_tick = dl_start;
    let mut hdr_end: Option<usize> = None;
    let mut content_len: Option<usize> = None;
    let mut showed_progress = false;

    let mut update_progress = |resp: &[u8], force: bool| -> bool {
        if hdr_end.is_none() {
            if let Some(p) = resp.windows(4).position(|w| w == b"\r\n\r\n") {
                let end = p + 4;
                hdr_end = Some(end);
                if let Ok(hs) = core::str::from_utf8(&resp[..end]) {
                    content_len = hs.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    });
                }
            }
        }

        let now = interrupts::ticks();
        if !force && now.wrapping_sub(last_ui_tick) < 10 {
            return false;
        }
        let body_bytes = resp.len().saturating_sub(hdr_end.unwrap_or(resp.len()));
        if !force && body_bytes < 4096 {
            return false;
        }
        last_ui_tick = now;

        let elapsed_ticks = now.wrapping_sub(dl_start).max(1) as usize;
        let kbps = (body_bytes * (interrupts::TIMER_HZ as usize)) / (elapsed_ticks * 1024);

        if let Some(total) = content_len.filter(|&t| t > 0) {
            let pct = ((body_bytes * 100) / total).min(100);
            let filled = (pct * 20) / 100;
            let mut bar = [b' '; 20];
            for b in bar.iter_mut().take(filled) {
                *b = b'#';
            }
            let bar_str = core::str::from_utf8(&bar).unwrap_or("");
            print!(
                "\rDownloading: [{}] {:>3}% ({}/{} KiB) @ {} KiB/s   ",
                bar_str,
                pct,
                body_bytes / 1024,
                total / 1024,
                kbps
            );
        } else {
            print!(
                "\rDownloading: {} KiB @ {} KiB/s   ",
                body_bytes / 1024,
                kbps
            );
        }
        true
    };

    if url.https {
        // Heap-allocate 16 KiB TLS record buffers so kernel stack stays tiny
        let mut rx_record = vec![0u8; 16640];
        let mut tx_record = vec![0u8; 16640];
        let config: TlsConfig<Aes128GcmSha256> = TlsConfig::new()
            .with_server_name(&url.host)
            .enable_rsa_signatures();
        let mut rng = TlsRng::new();
        let mut tls = TlsConnection::new(stream, &mut rx_record, &mut tx_record);

        if let Err(e) = tls.open::<_, NoVerify>(TlsContext::new(&config, &mut rng)) {
            println!("TLS 1.3 handshake failed: {:?}", e);
            return None;
        }
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        println!("TLS 1.3: Handshake OK (AES-128-GCM-SHA256)");
        vga_buffer::clear_color();

        if let Err(e) = tls.write_all(req.as_bytes()) {
            println!("TLS write error: {:?}", e);
            return None;
        }
        let _ = tls.flush();

        while response.len() < max_bytes {
            match tls.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let take = n.min(max_bytes - response.len());
                    response.extend_from_slice(&chunk[..take]);
                    if update_progress(&response, false) {
                        showed_progress = true;
                    }
                }
                Err(_) => break,
            }
        }
    } else {
        if stream.write_all(req.as_bytes()).is_err() {
            println!("HTTP: Write failed.");
            return None;
        }
        while response.len() < max_bytes {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let take = n.min(max_bytes - response.len());
                    response.extend_from_slice(&chunk[..take]);
                    if update_progress(&response, false) {
                        showed_progress = true;
                    }
                }
                Err(_) => break,
            }
        }
    }

    if showed_progress {
        let _ = update_progress(&response, true);
        println!();
    }

    Some(response)
}

/// Perform an HTTP/1.0 or HTTPS (TLS 1.3) GET request with automatic 301/302 redirects.
pub fn curl(arg: &str) {
    if !nic_is_present() {
        println!("No Ethernet NIC detected.");
        return;
    }

    let tokens: Vec<&str> = arg.split_whitespace().collect();
    if tokens.is_empty() {
        println!("Usage: curl <url> [-o file | file]");
        println!("  e.g. curl https://example.com");
        println!("  e.g. curl https://example.com -o page.html");
        return;
    }

    let url_str = tokens[0];
    let mut explicit_path: Option<&str> = None;
    let mut save_file: Option<&str> = None;
    let mut pipe_to_view = false;

    let mut i = 1;
    while i < tokens.len() {
        if tokens[i] == ">" && i + 1 < tokens.len() && tokens[i + 1].eq_ignore_ascii_case("view") {
            pipe_to_view = true;
            i += 2;
        } else if tokens[i].eq_ignore_ascii_case(">view") {
            pipe_to_view = true;
            i += 1;
        } else if tokens[i] == "-o" && i + 1 < tokens.len() {
            save_file = Some(tokens[i + 1]);
            i += 2;
        } else if tokens[i].starts_with('/') && explicit_path.is_none() && !url_str.contains("://") {
            explicit_path = Some(tokens[i]);
            i += 1;
        } else {
            save_file = Some(tokens[i]);
            i += 1;
        }
    }

    let Some(mut cur_url) = parse_url(url_str, explicit_path) else {
        println!("Invalid URL: '{}'", url_str);
        return;
    };

    for _hop in 0..4 {
        let Some(response) = fetch_once(&cur_url) else {
            return;
        };
        if response.is_empty() {
            println!("HTTP: Empty response.");
            return;
        }

        let split_pos = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4);
        let (headers, body) = match split_pos {
            Some(p) => (&response[..p], &response[p..]),
            None => (&response[..0], &response[..]),
        };

        if let Ok(hdr_str) = core::str::from_utf8(headers) {
            let status_line = hdr_str.lines().next().unwrap_or("");
            let is_redir = status_line.contains(" 301 ")
                || status_line.contains(" 302 ")
                || status_line.contains(" 307 ")
                || status_line.contains(" 308 ");
            if is_redir {
                if let Some(loc) = hdr_str.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("location") {
                        Some(v.trim())
                    } else {
                        None
                    }
                }) {
                    println!("Redirect -> {}", loc);
                    if loc.starts_with("http://") || loc.starts_with("https://") {
                        if let Some(next) = parse_url(loc, None) {
                            cur_url = next;
                            continue;
                        }
                    } else if loc.starts_with('/') {
                        cur_url.path = loc.to_string();
                        continue;
                    }
                }
            }
        }

        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!(
            "HTTP: Received {} bytes ({} B headers, {} B body)",
            response.len(),
            headers.len(),
            body.len()
        );
        vga_buffer::clear_color();

        if pipe_to_view {
            let short = cur_url
                .path
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("RAM");
            crate::viewer::start_from_bytes(short, body);
        } else if let Some(fname) = save_file {
            ramfs::write(fname, body);
            println!("Saved body to '{}' ({} B).", fname, body.len());
        } else {
            if let Ok(hdr_str) = core::str::from_utf8(headers) {
                if let Some(first_line) = hdr_str.lines().next() {
                    vga_buffer::set_color(Color::Yellow, Color::Black);
                    println!("{}", first_line.trim());
                    vga_buffer::clear_color();
                }
            }
            let preview_len = body.len().min(600);
            let text = String::from_utf8_lossy(&body[..preview_len]);
            println!("{}", text);
            if body.len() > preview_len {
                println!(
                    "... ({} more bytes — use '-o <file>' to save)",
                    body.len() - preview_len
                );
            }
        }
        return;
    }

    println!("HTTP: Too many redirects.");
}

/// Fetch the raw HTTP/HTTPS (TLS 1.3) response body for a URL (with automatic redirects).
/// Used by ArnsScript (`fetch` and `download` statements).
pub fn fetch_body(url_str: &str) -> Option<Vec<u8>> {
    if !nic_is_present() {
        return None;
    }
    let mut cur_url = parse_url(url_str, None)?;
    for _hop in 0..4 {
        let response = fetch_once(&cur_url)?;
        if response.is_empty() {
            return None;
        }
        let split_pos = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4);
        let (headers, body) = match split_pos {
            Some(p) => (&response[..p], &response[p..]),
            None => (&response[..0], &response[..]),
        };

        if let Ok(hdr_str) = core::str::from_utf8(headers) {
            let status_line = hdr_str.lines().next().unwrap_or("");
            let is_redir = status_line.contains(" 301 ")
                || status_line.contains(" 302 ")
                || status_line.contains(" 307 ")
                || status_line.contains(" 308 ");
            if is_redir {
                if let Some(loc) = hdr_str.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("location") {
                        Some(v.trim())
                    } else {
                        None
                    }
                }) {
                    if loc.starts_with("http://") || loc.starts_with("https://") {
                        if let Some(next) = parse_url(loc, None) {
                            cur_url = next;
                            continue;
                        }
                    } else if loc.starts_with('/') {
                        cur_url.path = loc.to_string();
                        continue;
                    }
                }
            }
        }
        return Some(body.to_vec());
    }
    None
}

/// Run an HTTP/HTTPS network speed benchmark measuring DNS, TCP connect, TLS 1.3 handshake, and throughput.
/// Usage: `speedtest [kb | url]` (defaults to 512 KiB via Cloudflare HTTPS speed endpoint).
pub fn speedtest(arg: &str) {
    if !nic_is_present() {
        println!("No Ethernet NIC detected.");
        return;
    }

    let trimmed = arg.trim();
    let url_string = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        let kb = trimmed.parse::<usize>().unwrap_or(512).clamp(16, 4096);
        format!("https://speed.cloudflare.com/__down?bytes={}", kb * 1024)
    };

    let Some(url) = parse_url(&url_string, None) else {
        println!("Invalid speedtest URL.");
        return;
    };

    vga_buffer::set_color(Color::Yellow, Color::Black);
    println!("=== ArnsOS Network SpeedTest ({}) ===", if url.https { "HTTPS / TLS 1.3" } else { "HTTP" });
    vga_buffer::clear_color();
    println!("  Target     : {}://{}:{}{}", if url.https { "https" } else { "http" }, url.host, url.port, url.path);

    let hz = interrupts::TIMER_HZ;

    // 1. DNS Latency
    let t_dns0 = interrupts::ticks();
    let Some(dst_ip) = dns_resolve(&url.host) else {
        println!("  DNS Lookup : FAILED for '{}'", url.host);
        return;
    };
    let dns_ms = ((interrupts::ticks().wrapping_sub(t_dns0)) * 1000) / hz;
    println!(
        "  DNS Lookup : {}.{}.{}.{} ({} ms)",
        dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3], dns_ms
    );

    // 2. TCP Handshake Latency
    let t_tcp0 = interrupts::ticks();
    let Some(mut stream) = TcpStream::connect(dst_ip, url.port) else {
        println!("  TCP Connect: FAILED");
        return;
    };
    let tcp_ms = ((interrupts::ticks().wrapping_sub(t_tcp0)) * 1000) / hz;
    println!("  TCP Connect: {}:{} ({} ms RTT)", url.host, url.port, tcp_ms);

    let req = format!(
        concat!("GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: ArnsOS/", env!("CARGO_PKG_VERSION"), "\r\nAccept: */*\r\nConnection: close\r\n\r\n"),
        url.path, url.host
    );

    let mut chunk = [0u8; 2048];
    let mut total_bytes = 0usize;
    let max_bytes = 4 * 1024 * 1024;
    let t_dl0: u64;

    if url.https {
        let mut rx_record = vec![0u8; 16640];
        let mut tx_record = vec![0u8; 16640];
        let config: TlsConfig<Aes128GcmSha256> = TlsConfig::new()
            .with_server_name(&url.host)
            .enable_rsa_signatures();
        let mut rng = TlsRng::new();
        let mut tls = TlsConnection::new(stream, &mut rx_record, &mut tx_record);

        let t_tls0 = interrupts::ticks();
        if let Err(e) = tls.open::<_, NoVerify>(TlsContext::new(&config, &mut rng)) {
            println!("  TLS 1.3    : Handshake FAILED ({:?})", e);
            return;
        }
        let tls_ms = ((interrupts::ticks().wrapping_sub(t_tls0)) * 1000) / hz;
        println!("  TLS 1.3    : AES-128-GCM-SHA256 Handshake ({} ms)", tls_ms);

        if tls.write_all(req.as_bytes()).is_err() {
            println!("  Transfer   : Write failed.");
            return;
        }
        let _ = tls.flush();

        t_dl0 = interrupts::ticks();
        let mut last_ui = t_dl0;
        while total_bytes < max_bytes {
            match tls.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    total_bytes += n;
                    let now = interrupts::ticks();
                    if now.wrapping_sub(last_ui) >= 10 {
                        last_ui = now;
                        let elapsed = now.wrapping_sub(t_dl0).max(1) as usize;
                        let kib_s = (total_bytes * (hz as usize)) / (elapsed * 1024);
                        print!("\r  Streaming  : {} KiB @ {} KiB/s   ", total_bytes / 1024, kib_s);
                    }
                }
                Err(_) => break,
            }
        }
    } else {
        if stream.write_all(req.as_bytes()).is_err() {
            println!("  Transfer   : Write failed.");
            return;
        }
        t_dl0 = interrupts::ticks();
        let mut last_ui = t_dl0;
        while total_bytes < max_bytes {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    total_bytes += n;
                    let now = interrupts::ticks();
                    if now.wrapping_sub(last_ui) >= 10 {
                        last_ui = now;
                        let elapsed = now.wrapping_sub(t_dl0).max(1) as usize;
                        let kib_s = (total_bytes * (hz as usize)) / (elapsed * 1024);
                        print!("\r  Streaming  : {} KiB @ {} KiB/s   ", total_bytes / 1024, kib_s);
                    }
                }
                Err(_) => break,
            }
        }
    }

    let dl_ticks = interrupts::ticks().wrapping_sub(t_dl0).max(1);
    let dl_ms = (dl_ticks * 1000) / hz;
    let kib_s = ((total_bytes as u64) * hz) / (dl_ticks * 1024);
    let mbps_x100 = ((total_bytes as u64) * 8 * hz * 100) / (dl_ticks * 1_000_000);

    print!("\r");
    vga_buffer::set_color(Color::LightGreen, Color::Black);
    println!(
        "  Result     : {} KiB in {} ms -> {} KiB/s ({}.{:02} Mbps)      ",
        total_bytes / 1024,
        dl_ms,
        kib_s,
        mbps_x100 / 100,
        mbps_x100 % 100
    );
    vga_buffer::clear_color();
}

/// Fetch a URL (`http://` or `https://` TLS 1.3) with automatic redirects, returning
/// `(final_url, headers_string, body_bytes)`. Used by `ArnsWeb` browser.
pub fn fetch_url_full(url_str: &str) -> Result<(String, String, Vec<u8>), String> {
    if !nic_is_present() {
        return Err("No Ethernet NIC detected".to_string());
    }
    let mut cur_url = parse_url(url_str, None).ok_or_else(|| format!("Invalid URL: {}", url_str))?;
    for _hop in 0..4 {
        let response = fetch_once(&cur_url).ok_or_else(|| format!("Connection failed to {}", cur_url.host))?;
        if response.is_empty() {
            return Err("Empty HTTP response".to_string());
        }
        let split_pos = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4);
        let (headers, body) = match split_pos {
            Some(p) => (&response[..p], &response[p..]),
            None => (&response[..0], &response[..]),
        };
        let hdr_str = String::from_utf8_lossy(headers).into_owned();
        let status_line = hdr_str.lines().next().unwrap_or("");
        let is_redir = status_line.contains(" 301 ")
            || status_line.contains(" 302 ")
            || status_line.contains(" 307 ")
            || status_line.contains(" 308 ");
        if is_redir {
            if let Some(loc) = hdr_str.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.eq_ignore_ascii_case("location") {
                    Some(v.trim())
                } else {
                    None
                }
            }) {
                if loc.starts_with("http://") || loc.starts_with("https://") {
                    if let Some(next) = parse_url(loc, None) {
                        cur_url = next;
                        continue;
                    }
                } else if loc.starts_with('/') {
                    cur_url.path = loc.to_string();
                    continue;
                }
            }
        }
        let scheme = if cur_url.https { "https" } else { "http" };
        let final_url = if (cur_url.https && cur_url.port == 443) || (!cur_url.https && cur_url.port == 80) {
            format!("{}://{}{}", scheme, cur_url.host, cur_url.path)
        } else {
            format!("{}://{}:{}{}", scheme, cur_url.host, cur_url.port, cur_url.path)
        };
        return Ok((final_url, hdr_str, body.to_vec()));
    }
    Err("Too many redirects".to_string())
}

fn fetch_range_once(url: &ParsedUrl, start: usize, end_inclusive: usize) -> Option<(String, Vec<u8>)> {
    let dst_ip = dns_resolve(&url.host)?;
    let mut stream = TcpStream::connect(dst_ip, url.port)?;

    let host_hdr = if (url.https && url.port == 443) || (!url.https && url.port == 80) {
        url.host.clone()
    } else {
        format!("{}:{}", url.host, url.port)
    };
    let req = format!(
        concat!(
            "GET {} HTTP/1.1\r\n",
            "Host: {}\r\n",
            "User-Agent: ArnsOS/", env!("CARGO_PKG_VERSION"), "\r\n",
            "Accept: */*\r\n",
            "Range: bytes={}-{}\r\n",
            "Connection: close\r\n\r\n"
        ),
        url.path, host_hdr, start, end_inclusive
    );

    let want_max = end_inclusive.saturating_sub(start).saturating_add(1).min(32 * 1024 * 1024);
    let max_resp = want_max.saturating_add(16 * 1024);
    let mut response = Vec::with_capacity(want_max.min(256 * 1024) + 1024);
    let mut chunk = [0u8; 4096];
    let mut hdr_end: Option<usize> = None;
    let mut expected_body: Option<usize> = None;

    let check_done = |resp: &[u8], hdr_end: &mut Option<usize>, expected_body: &mut Option<usize>| -> bool {
        if hdr_end.is_none() {
            if let Some(p) = resp.windows(4).position(|w| w == b"\r\n\r\n") {
                let end = p + 4;
                *hdr_end = Some(end);
                if let Ok(hs) = core::str::from_utf8(&resp[..end]) {
                    *expected_body = hs.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    });
                }
            }
        }
        if let (Some(he), Some(eb)) = (*hdr_end, *expected_body) {
            if resp.len() >= he + eb {
                return true;
            }
        }
        false
    };

    if url.https {
        let mut rx_record = vec![0u8; 16640];
        let mut tx_record = vec![0u8; 16640];
        let config: TlsConfig<Aes128GcmSha256> = TlsConfig::new()
            .with_server_name(&url.host)
            .enable_rsa_signatures();
        let mut rng = TlsRng::new();
        let mut tls = TlsConnection::new(stream, &mut rx_record, &mut tx_record);
        if tls.open::<_, NoVerify>(TlsContext::new(&config, &mut rng)).is_err() {
            return None;
        }
        if tls.write_all(req.as_bytes()).is_err() {
            return None;
        }
        let _ = tls.flush();
        while response.len() < max_resp {
            crate::ac97::poll();
            match tls.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    response.extend_from_slice(&chunk[..n]);
                    if check_done(&response, &mut hdr_end, &mut expected_body) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    } else {
        if stream.write_all(req.as_bytes()).is_err() {
            return None;
        }
        while response.len() < max_resp {
            crate::ac97::poll();
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    response.extend_from_slice(&chunk[..n]);
                    if check_done(&response, &mut hdr_end, &mut expected_body) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    let he = hdr_end?;
    let hdr_str = String::from_utf8_lossy(&response[..he]).into_owned();
    let body_end = if let Some(eb) = expected_body {
        (he + eb).min(response.len())
    } else {
        response.len()
    };
    Some((hdr_str, response[he..body_end].to_vec()))
}

/// Fetch a byte range `[start, start + len)` from an HTTP/HTTPS server using `Range: bytes=...`.
/// Returns `(bytes, total_file_size_if_known)` and follows redirects automatically.
/// Polls AC'97 during network transfers so streaming audio never stutters.
pub fn fetch_range_with_total(url_str: &str, start: usize, len: usize) -> Result<(Vec<u8>, Option<usize>), String> {
    if !nic_is_present() {
        return Err("No Ethernet NIC detected".to_string());
    }
    if len == 0 {
        return Ok((Vec::new(), None));
    }
    let end_incl = start.saturating_add(len).saturating_sub(1);
    let mut cur_url = parse_url(url_str, None).ok_or_else(|| format!("Invalid URL: {}", url_str))?;

    for _hop in 0..4 {
        let (hdr_str, body) = fetch_range_once(&cur_url, start, end_incl)
            .ok_or_else(|| format!("HTTP Range connection failed to {}:{}", cur_url.host, cur_url.port))?;
        let status_line = hdr_str.lines().next().unwrap_or("");
        let is_redir = status_line.contains(" 301 ")
            || status_line.contains(" 302 ")
            || status_line.contains(" 307 ")
            || status_line.contains(" 308 ");
        if is_redir {
            if let Some(loc) = hdr_str.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.eq_ignore_ascii_case("location") { Some(v.trim()) } else { None }
            }) {
                if loc.starts_with("http://") || loc.starts_with("https://") {
                    if let Some(next) = parse_url(loc, None) {
                        cur_url = next;
                        continue;
                    }
                } else if loc.starts_with('/') {
                    cur_url.path = loc.to_string();
                    continue;
                }
            }
        }
        if status_line.contains(" 401 ") || status_line.contains(" 403 ") {
            return Err(format!("HTTP Auth Required ({}) — try adding ?apikey=... to the URL", status_line.trim()));
        }
        if status_line.contains(" 404 ") {
            return Err("HTTP 404 Not Found".to_string());
        }
        // Parse `Content-Range: bytes A-B/TOTAL`
        let total_from_range = hdr_str.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.eq_ignore_ascii_case("content-range") {
                let slash = v.rfind('/')?;
                v[slash + 1..].trim().parse::<usize>().ok()
            } else {
                None
            }
        });
        let total = total_from_range.or_else(|| {
            if status_line.contains(" 200 ") {
                hdr_str.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        });
        return Ok((body, total));
    }
    Err("Too many redirects".to_string())
}
