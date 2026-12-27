use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use pc_keyboard::{DecodedKey, HandleControl, KeyCode, Keyboard, ScancodeSet1, layouts};

use crate::net::{
    ETHERTYPE_ARP, ETHERTYPE_IPV4, IP_PROTO_TCP, handle_arp, learn_arp, nic_is_present, nic_recv,
    send_tcp_segment, summary,
};
use crate::vga_buffer::{self, Color};
use crate::{allocator, fb, interrupts, println, ramfs, rtc, sound};

fn content_type_for(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".bmp") {
        "image/bmp"
    } else if lower.ends_with(".txt") || lower.ends_with(".as") || lower.ends_with(".md") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(hex_str) = core::str::from_utf8(&b[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    if val >= 0x20 && val <= 0x7E && val != b'/' && val != b'\\' {
                        out.push(val as char);
                    }
                    i += 3;
                    continue;
                }
            }
        }
        if b[i] != b'/' && b[i] != b'\\' {
            out.push(b[i] as char);
        }
        i += 1;
    }
    out
}

fn build_dashboard_html(reqs_served: usize) -> Vec<u8> {
    let (fb_w, fb_h) = fb::dimensions();
    let (h_used, h_free, h_total) = allocator::stats();
    let (d_used, d_total, d_count) = ramfs::disk_usage();
    let (nic, up, mac, ip, gw, dns) = summary();
    let dt = rtc::read_datetime();
    let uptime_s = interrupts::ticks() / interrupts::TIMER_HZ;
    let h_pct = (h_used * 100) / h_total.max(1);
    let d_pct = (d_used * 100) / d_total.max(1);

    let mut file_rows = String::new();
    for (name, size) in ramfs::list() {
        let ctype = content_type_for(&name);
        file_rows.push_str(&format!(
            "<tr><td><a href=\"/files/{0}\">{0}</a></td><td>{1} B ({2} KiB)</td><td>{3}</td><td><a class=\"btn\" href=\"/files/{0}\">Open</a> <button class=\"btn del\" onclick=\"delFile('{0}')\">Del</button></td></tr>",
            name,
            size,
            (size + 1023) / 1024,
            ctype
        ));
    }

    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>ArnsOS Live Web Server</title>\
<style>\
body{{background:#0d1320;color:#e6eef8;font-family:system-ui,monospace;margin:0;padding:24px}}\
.wrap{{max-width:960px;margin:0 auto}}\
h1{{color:#38bdf8;margin:0 0 6px 0}}h2{{color:#7dd3fc;border-bottom:1px solid #1e293b;padding-bottom:6px}}\
.sub{{color:#94a3b8;margin-bottom:20px}}\
.grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(280px,1fr));gap:16px;margin-bottom:20px}}\
.card{{background:#162033;border:1px solid #283a5a;border-radius:8px;padding:16px}}\
.bar{{background:#0b101b;border:1px solid #334155;height:14px;border-radius:4px;overflow:hidden;margin-top:8px}}\
.fill{{background:#38bdf8;height:100%}}.fill2{{background:#4ade80;height:100%}}\
table{{width:100%;border-collapse:collapse;background:#162033;border:1px solid #283a5a;border-radius:8px;overflow:hidden}}\
th,td{{text-align:left;padding:10px 14px;border-bottom:1px solid #1e293b}}\
th{{background:#1e2b45;color:#7dd3fc}}a{{color:#38bdf8;text-decoration:none}}a:hover{{text-decoration:underline}}\
.btn{{background:#0284c7;color:#fff;padding:5px 11px;border-radius:4px;font-size:13px;border:none;cursor:pointer;display:inline-block}}\
.btn:hover{{background:#0369a1}}.del{{background:#b91c1c;margin-left:6px}}.del:hover{{background:#991b1b}}\
.upbox{{display:flex;gap:12px;align-items:center;flex-wrap:wrap}}\
#upst{{color:#4ade80;font-size:13px}}\
</style></head><body><div class=\"wrap\">\
<h1>ArnsOS Web Control Center</h1>\
<div class=\"sub\">Served live from bare-metal x86_64 Rust Kernel | Uptime: {0}s | RTC: {1:04}-{2:02}-{3:02} {4:02}:{5:02}:{6:02} UTC | Requests: {7}</div>\
<div class=\"grid\">\
<div class=\"card\"><b>Kernel Heap (RAM)</b><br>{8} / {9} KiB ({10}% used, {11} KiB free)<div class=\"bar\"><div class=\"fill\" style=\"width:{10}%\"></div></div></div>\
<div class=\"card\"><b>ArnsFS Storage ({12})</b><br>{13} / {14} KiB ({15} files, {16}% used)<div class=\"bar\"><div class=\"fill2\" style=\"width:{16}%\"></div></div></div>\
<div class=\"card\"><b>Hardware & Network</b><br>Display: HD {17}x{18} 32bpp<br>NIC: {19} ({20})<br>MAC: {21:02x}:{22:02x}:{23:02x}:{24:02x}:{25:02x}:{26:02x}<br>IPv4: {27}.{28}.{29}.{30} | GW: {31}.{32}.{33}.{34} | DNS: {35}.{36}.{37}.{38}</div>\
</div>\
<div class=\"card\" style=\"margin-bottom:20px\">\
<b>Upload Files to ArnsFS (128 MiB AHCI Disk)</b><br><br>\
<div class=\"upbox\">\
<input type=\"file\" id=\"upfile\" multiple>\
<button class=\"btn\" onclick=\"uploadFile()\">Upload to ArnsOS</button>\
<span id=\"upst\"></span>\
</div></div>\
<h2>ArnsFS Files ({15})</h2>\
<table><tr><th>Filename</th><th>Size</th><th>MIME Type</th><th>Action</th></tr>{39}</table>\
<p style=\"color:#64748b;margin-top:20px;font-size:13px\">JSON Telemetry API: <a href=\"/api/status\">/api/status</a></p>\
</div>\
<script>\
async function uploadFile(){{\
const inp=document.getElementById('upfile');const st=document.getElementById('upst');\
if(!inp.files.length){{st.textContent='Select one or more files first.';return;}}\
const total=inp.files.length;let ok=0;\
for(let i=0;i<total;i++){{\
const f=inp.files[i];st.textContent='Uploading ['+(i+1)+'/'+total+'] '+f.name+' ('+f.size+' B)...';\
try{{\
const r=await fetch('/upload/'+encodeURIComponent(f.name),{{method:'POST',body:f}});\
if(r.ok)ok++;\
}}catch(e){{st.textContent='Error on '+f.name+': '+e;return;}}\
}}\
st.textContent='Uploaded '+ok+'/'+total+' file(s) to ArnsFS!';\
setTimeout(()=>location.reload(),400);\
}}\
async function delFile(n){{\
if(!confirm('Delete '+n+'?'))return;\
await fetch('/delete/'+encodeURIComponent(n),{{method:'POST'}});\
location.reload();\
}}\
</script></body></html>",
        uptime_s,
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second,
        reqs_served,
        h_used / 1024, h_total / 1024, h_pct, h_free / 1024,
        ramfs::backend_name(),
        d_used / 1024, d_total / 1024, d_count, d_pct,
        fb_w, fb_h,
        nic, if up { "LINK UP" } else { "DOWN" },
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
        ip[0], ip[1], ip[2], ip[3],
        gw[0], gw[1], gw[2], gw[3],
        dns[0], dns[1], dns[2], dns[3],
        file_rows
    );
    html.into_bytes()
}

fn build_http_response(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let hdr = format!(
        concat!("HTTP/1.0 {}\r\nServer: ArnsHTTPD/", env!("CARGO_PKG_VERSION"), "\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n"),
        status,
        content_type,
        body.len()
    );
    let mut out = Vec::with_capacity(hdr.len() + body.len());
    out.extend_from_slice(hdr.as_bytes());
    out.extend_from_slice(body);
    out
}

struct ActiveConn {
    client_ip: [u8; 4],
    client_port: u16,
    srv_seq: u32,
    srv_ack: u32,
    rx_buf: Vec<u8>,
    hdr_end: Option<usize>,
    content_len: usize,
}

pub struct HttpdServer {
    port: u16,
    reqs_served: usize,
    last_req: String,
    conn: Option<ActiveConn>,
}

impl HttpdServer {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            reqs_served: 0,
            last_req: String::new(),
            conn: None,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn reqs_served(&self) -> usize {
        self.reqs_served
    }

    pub fn last_req(&self) -> &str {
        &self.last_req
    }

    /// Process up to `max_packets` pending NIC frames without blocking.
    pub fn poll_packets(&mut self, max_packets: usize, verbose: bool) {
        let mut buf = [0u8; 2048];
        let port = self.port;

        for _ in 0..max_packets {
            let Some(len) = nic_recv(&mut buf) else {
                break;
            };
            if len < 14 {
                continue;
            }
            let mut src_mac = [0u8; 6];
            src_mac.copy_from_slice(&buf[6..12]);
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
            if ihl < 20 || ip_hdr[9] != IP_PROTO_TCP || ip_end < ihl + 20 {
                continue;
            }

            let client_ip = [ip_hdr[12], ip_hdr[13], ip_hdr[14], ip_hdr[15]];
            learn_arp(client_ip, src_mac);

            let tcp = &ip_hdr[ihl..ip_end];
            let client_port = u16::from_be_bytes([tcp[0], tcp[1]]);
            let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
            if dst_port != port {
                continue;
            }

            let seg_seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
            let data_off = ((tcp[12] >> 4) as usize) * 4;
            if data_off < 20 || data_off > tcp.len() {
                continue;
            }
            let flags = tcp[13];
            let payload = &tcp[data_off..];

            // 1. Incoming SYN (new connection)
            if (flags & 0x02) != 0 && (flags & 0x10) == 0 {
                let srv_seq = 0x5000_0000u32 ^ (unsafe { core::arch::x86_64::_rdtsc() } as u32);
                let srv_ack = seg_seq.wrapping_add(1);
                let _ = send_tcp_segment(client_ip, port, client_port, srv_seq, srv_ack, 0x12, &[]);
                self.conn = Some(ActiveConn {
                    client_ip,
                    client_port,
                    srv_seq: srv_seq.wrapping_add(1),
                    srv_ack,
                    rx_buf: Vec::new(),
                    hdr_end: None,
                    content_len: 0,
                });
                continue;
            }

            // 2. Incoming TCP payload (supports multi-packet POST uploads!)
            if !payload.is_empty() {
                let matching = matches!(
                    self.conn.as_ref(),
                    Some(c) if c.client_ip == client_ip && c.client_port == client_port
                );
                if !matching {
                    let srv_seq = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
                    self.conn = Some(ActiveConn {
                        client_ip,
                        client_port,
                        srv_seq,
                        srv_ack: seg_seq,
                        rx_buf: Vec::new(),
                        hdr_end: None,
                        content_len: 0,
                    });
                }

                const MAX_HTTP_RX_BYTES: usize = 8 * 1024 * 1024;
                let c = self.conn.as_mut().unwrap();
                if seg_seq == c.srv_ack {
                    if c.rx_buf.len().saturating_add(payload.len()) > MAX_HTTP_RX_BYTES {
                        let resp = b"HTTP/1.1 413 Payload Too Large\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
                        let _ = send_tcp_segment(client_ip, port, client_port, c.srv_seq, c.srv_ack, 0x19, resp);
                        self.conn = None;
                        continue;
                    }
                    c.rx_buf.extend_from_slice(payload);
                    c.srv_ack = c.srv_ack.wrapping_add(payload.len() as u32);
                }
                let _ = send_tcp_segment(client_ip, port, client_port, c.srv_seq, c.srv_ack, 0x10, &[]);

                if c.hdr_end.is_none() {
                    if let Some(p) = c.rx_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = p + 4;
                        c.hdr_end = Some(end);
                        if let Ok(hs) = core::str::from_utf8(&c.rx_buf[..end]) {
                            c.content_len = hs
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    if k.eq_ignore_ascii_case("content-length") {
                                        v.trim().parse::<usize>().ok()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0);
                        }
                        if c.content_len > 0 {
                            let (_, heap_free, _) = allocator::stats();
                            let (disk_used, disk_total, _) = ramfs::disk_usage();
                            let disk_free = disk_total.saturating_sub(disk_used);
                            let max_ram = heap_free.saturating_sub(16 * 1024 * 1024) / 2;
                            if c.content_len > max_ram || c.content_len > disk_free {
                                let msg = format!(
                                    "File too large ({} KiB). Free disk: {} KiB, max upload RAM: {} KiB.",
                                    c.content_len / 1024,
                                    disk_free / 1024,
                                    max_ram / 1024
                                );
                                let resp = build_http_response(
                                    "413 Payload Too Large",
                                    "text/plain; charset=utf-8",
                                    msg.as_bytes(),
                                );
                                let srv_seq = c.srv_seq;
                                let srv_ack = c.srv_ack;
                                let _ = send_tcp_segment(
                                    client_ip,
                                    port,
                                    client_port,
                                    srv_seq,
                                    srv_ack,
                                    0x18,
                                    &resp,
                                );
                                let _ = send_tcp_segment(
                                    client_ip,
                                    port,
                                    client_port,
                                    srv_seq.wrapping_add(resp.len() as u32),
                                    srv_ack,
                                    0x11,
                                    &[],
                                );
                                self.conn = None;
                                continue;
                            }
                        }
                        if false {
                        }
                    }
                }

                let ready = match c.hdr_end {
                    Some(end) => c.rx_buf.len() >= end + c.content_len,
                    None => false,
                };
                if !ready {
                    continue;
                }

                let finished = self.conn.take().unwrap();
                let hdr_end = finished.hdr_end.unwrap();
                let req_hdr = core::str::from_utf8(&finished.rx_buf[..hdr_end]).unwrap_or("");
                let req_body = &finished.rx_buf
                    [hdr_end..(hdr_end + finished.content_len).min(finished.rx_buf.len())];

                let first_line = req_hdr.lines().next().unwrap_or("GET / HTTP/1.0");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let raw_path = parts.next().unwrap_or("/");
                let path = raw_path.split('?').next().unwrap_or(raw_path);

                self.reqs_served += 1;

                let (status, ctype, body) = if method == "POST" {
                    if let Some(enc_name) = path.strip_prefix("/upload/") {
                        let fname = percent_decode(enc_name);
                        if fname.is_empty() {
                            ("400 Bad Request", "text/plain; charset=utf-8", b"Missing filename".to_vec())
                        } else {
                            ramfs::write(&fname, req_body);
                            let msg = format!("Uploaded '{}' ({} B) to ArnsFS!", fname, req_body.len());
                            ("200 OK", "text/plain; charset=utf-8", msg.into_bytes())
                        }
                    } else if let Some(enc_name) = path.strip_prefix("/delete/") {
                        let fname = percent_decode(enc_name);
                        if ramfs::remove(&fname) {
                            ("200 OK", "text/plain; charset=utf-8", b"Deleted".to_vec())
                        } else {
                            ("404 Not Found", "text/plain; charset=utf-8", b"Not Found".to_vec())
                        }
                    } else {
                        ("404 Not Found", "text/plain; charset=utf-8", b"Unknown POST endpoint".to_vec())
                    }
                } else if path == "/" || path == "/index.html" {
                    ("200 OK", "text/html; charset=utf-8", build_dashboard_html(self.reqs_served))
                } else if path == "/api/status" {
                    let (hu, hf, ht) = allocator::stats();
                    let (du, dt_b, dc) = ramfs::disk_usage();
                    let up_s = interrupts::ticks() / interrupts::TIMER_HZ;
                    let json = format!(
                        concat!("{{\"os\":\"ArnsOS\",\"version\":\"", env!("CARGO_PKG_VERSION"), "\",\"uptime_s\":{},\"heap_used\":{},\"heap_free\":{},\"heap_total\":{},\"disk_used\":{},\"disk_total\":{},\"files\":{}}}"),
                        up_s, hu, hf, ht, du, dt_b, dc
                    );
                    ("200 OK", "application/json", json.into_bytes())
                } else if let Some(enc_name) = path.strip_prefix("/files/") {
                    let fname = percent_decode(enc_name);
                    if let Some(file_bytes) = ramfs::read(&fname) {
                        ("200 OK", content_type_for(&fname), file_bytes)
                    } else {
                        ("404 Not Found", "text/plain; charset=utf-8", b"404 File Not Found in ArnsFS".to_vec())
                    }
                } else if let Some(file_bytes) = ramfs::read(path.trim_start_matches('/')) {
                    let fname = path.trim_start_matches('/');
                    ("200 OK", content_type_for(fname), file_bytes)
                } else {
                    ("404 Not Found", "text/plain; charset=utf-8", b"404 Not Found".to_vec())
                };

                let resp = build_http_response(status, ctype, &body);
                let byte_count = if method == "POST" { req_body.len() } else { body.len() };
                self.last_req = format!(
                    "{}.{}.{}.{} {} {} -> {} ({} B)",
                    client_ip[0], client_ip[1], client_ip[2], client_ip[3],
                    method, path, status, byte_count
                );
                if verbose {
                    vga_buffer::set_color(Color::LightGreen, Color::Black);
                    println!(
                        "  [{}.{}.{}.{}:{}] {} {} -> {} ({} B)",
                        client_ip[0], client_ip[1], client_ip[2], client_ip[3],
                        client_port, method, path, status, byte_count
                    );
                    vga_buffer::clear_color();
                }

                let mut srv_seq = finished.srv_seq;
                let srv_ack = finished.srv_ack;
                let mut sent = 0usize;
                while sent < resp.len() {
                    let chunk_len = (resp.len() - sent).min(1400);
                    let _ = send_tcp_segment(
                        client_ip,
                        port,
                        client_port,
                        srv_seq,
                        srv_ack,
                        0x18,
                        &resp[sent..sent + chunk_len],
                    );
                    srv_seq = srv_seq.wrapping_add(chunk_len as u32);
                    sent += chunk_len;
                }

                let _ = send_tcp_segment(client_ip, port, client_port, srv_seq, srv_ack, 0x11, &[]);
                continue;
            }

            // 3. Incoming FIN from client
            if (flags & 0x01) != 0 {
                let srv_seq = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
                let srv_ack = seg_seq.wrapping_add(1);
                let _ = send_tcp_segment(client_ip, port, client_port, srv_seq, srv_ack, 0x10, &[]);
                self.conn = None;
            }
        }
    }
}

/// Run the built-in ArnsOS HTTP server on `port` (default 80) until Esc or Q is pressed.
/// Supports GET dashboard, GET /files/<name>, GET /api/status, POST /upload/<name>, and POST /delete/<name>.
pub fn run(port: u16) {
    if !nic_is_present() {
        println!("No Ethernet NIC detected.");
        return;
    }

    let (_, _, _, ip, _, _) = summary();
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!(
        "=== ArnsHTTPD Web Server Listening on {}.{}.{}.{}:{} ===",
        ip[0], ip[1], ip[2], ip[3], port
    );
    vga_buffer::set_color(Color::Yellow, Color::Black);
    println!("  -> On Windows (QEMU): open http://localhost:8080 in Chrome/Edge/Firefox!");
    println!("  -> Tip: use 'service start httpd' to run it in the background!");
    println!("  -> Press Esc or Q to stop the server.\n");
    vga_buffer::clear_color();

    let mut kb = Keyboard::new(
        ScancodeSet1::new(),
        layouts::Us104Key,
        HandleControl::Ignore,
    );

    let mut server = HttpdServer::new(port);
    let mut last_tick = interrupts::ticks();

    loop {
        let now = interrupts::ticks();
        if now != last_tick {
            last_tick = now;
            sound::tick();
        }

        while let Some(sc) = interrupts::pop_scancode() {
            if let Ok(Some(ev)) = kb.add_byte(sc) {
                if let Some(key) = kb.process_keyevent(ev) {
                    match key {
                        DecodedKey::RawKey(KeyCode::Escape)
                        | DecodedKey::Unicode('\x1b')
                        | DecodedKey::Unicode('q')
                        | DecodedKey::Unicode('Q') => {
                            println!(
                                "ArnsHTTPD stopped ({} requests served).",
                                server.reqs_served()
                            );
                            return;
                        }
                        _ => {}
                    }
                }
            }
        }

        server.poll_packets(16, true);
        core::hint::spin_loop();
    }
}
