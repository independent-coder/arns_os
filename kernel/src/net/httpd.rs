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
            "<tr><td><a href=\"/files/{0}\">{0}</a></td><td>{1} B ({2} KiB)</td><td>{3}</td><td><a class=\"btn\" href=\"/files/{0}\">Open / Download</a></td></tr>",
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
.grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(280px,1fr));gap:16px;margin-bottom:24px}}\
.card{{background:#162033;border:1px solid #283a5a;border-radius:8px;padding:16px}}\
.bar{{background:#0b101b;border:1px solid #334155;height:14px;border-radius:4px;overflow:hidden;margin-top:8px}}\
.fill{{background:#38bdf8;height:100%}}.fill2{{background:#4ade80;height:100%}}\
table{{width:100%;border-collapse:collapse;background:#162033;border:1px solid #283a5a;border-radius:8px;overflow:hidden}}\
th,td{{text-align:left;padding:10px 14px;border-bottom:1px solid #1e293b}}\
th{{background:#1e2b45;color:#7dd3fc}}a{{color:#38bdf8;text-decoration:none}}a:hover{{text-decoration:underline}}\
.btn{{background:#0284c7;color:#fff;padding:4px 10px;border-radius:4px;font-size:13px}}\
</style></head><body><div class=\"wrap\">\
<h1>ArnsOS Web Control Center</h1>\
<div class=\"sub\">Served live from bare-metal x86_64 Rust Kernel | Uptime: {0}s | RTC: {1:04}-{2:02}-{3:02} {4:02}:{5:02}:{6:02} UTC | Requests: {7}</div>\
<div class=\"grid\">\
<div class=\"card\"><b>Kernel Heap (RAM)</b><br>{8} / {9} KiB ({10}% used, {11} KiB free)<div class=\"bar\"><div class=\"fill\" style=\"width:{10}%\"></div></div></div>\
<div class=\"card\"><b>ArnsFS Storage ({12})</b><br>{13} / {14} KiB ({15} files, {16}% used)<div class=\"bar\"><div class=\"fill2\" style=\"width:{16}%\"></div></div></div>\
<div class=\"card\"><b>Hardware & Network</b><br>Display: HD {17}x{18} 32bpp<br>NIC: {19} ({20})<br>MAC: {21:02x}:{22:02x}:{23:02x}:{24:02x}:{25:02x}:{26:02x}<br>IPv4: {27}.{28}.{29}.{30} | GW: {31}.{32}.{33}.{34} | DNS: {35}.{36}.{37}.{38}</div>\
</div>\
<h2>ArnsFS Files ({15})</h2>\
<table><tr><th>Filename</th><th>Size</th><th>MIME Type</th><th>Action</th></tr>{39}</table>\
<p style=\"color:#64748b;margin-top:20px;font-size:13px\">JSON Telemetry API: <a href=\"/api/status\">/api/status</a></p>\
</div></body></html>",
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
        "HTTP/1.0 {}\r\nServer: ArnsHTTPD/0.6\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        body.len()
    );
    let mut out = Vec::with_capacity(hdr.len() + body.len());
    out.extend_from_slice(hdr.as_bytes());
    out.extend_from_slice(body);
    out
}

/// Run the built-in ArnsOS HTTP server on `port` (default 80) until Esc or Q is pressed.
pub fn run(port: u16) {
    if !nic_is_present() {
        println!("No Ethernet NIC detected.");
        return;
    }

    let (_, _, _, ip, _, _) = summary();
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("=== ArnsHTTPD Web Server Listening on {}:{} ===", format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]), port);
    vga_buffer::set_color(Color::Yellow, Color::Black);
    println!("  -> On Windows (QEMU): open http://localhost:8080 in Chrome/Edge/Firefox!");
    println!("  -> On LAN (Bare-Metal): open http://{}.{}.{}.{}:{}/", ip[0], ip[1], ip[2], ip[3], port);
    println!("  -> Press Esc or Q to stop the server.\n");
    vga_buffer::clear_color();

    let mut kb = Keyboard::new(
        ScancodeSet1::new(),
        layouts::Us104Key,
        HandleControl::Ignore,
    );

    let mut buf = [0u8; 2048];
    let mut reqs_served = 0usize;
    let mut last_tick = interrupts::ticks();

    // Active connection tracking
    let mut active_client: Option<([u8; 4], u16, u32, u32)> = None; // (client_ip, client_port, srv_seq, srv_ack)

    loop {
        let now = interrupts::ticks();
        if now != last_tick {
            last_tick = now;
            sound::tick();
        }

        // Check keyboard for Esc / Q to stop server
        while let Some(sc) = interrupts::pop_scancode() {
            if let Ok(Some(ev)) = kb.add_byte(sc) {
                if let Some(key) = kb.process_keyevent(ev) {
                    match key {
                        DecodedKey::RawKey(KeyCode::Escape)
                        | DecodedKey::Unicode('\x1b')
                        | DecodedKey::Unicode('q')
                        | DecodedKey::Unicode('Q') => {
                            println!("ArnsHTTPD stopped ({} requests served).", reqs_served);
                            return;
                        }
                        _ => {}
                    }
                }
            }
        }

        let Some(len) = nic_recv(&mut buf) else {
            core::hint::spin_loop();
            continue;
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
        if ip_hdr[9] != IP_PROTO_TCP || ip_end < ihl + 20 {
            continue;
        }

        let client_ip = [ip_hdr[12], ip_hdr[13], ip_hdr[14], ip_hdr[15]];
        // Learn client/router MAC immediately so SYN-ACK never stalls on ARP
        learn_arp(client_ip, src_mac);

        let tcp = &ip_hdr[ihl..ip_end];
        let client_port = u16::from_be_bytes([tcp[0], tcp[1]]);
        let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
        if dst_port != port {
            continue;
        }

        let seg_seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
        let data_off = ((tcp[12] >> 4) as usize) * 4;
        if data_off > tcp.len() {
            continue;
        }
        let flags = tcp[13];
        let payload = &tcp[data_off..];

        // 1. Incoming SYN (new connection)
        if (flags & 0x02) != 0 && (flags & 0x10) == 0 {
            let srv_seq = 0x5000_0000u32 ^ (unsafe { core::arch::x86_64::_rdtsc() } as u32);
            let srv_ack = seg_seq.wrapping_add(1);
            let _ = send_tcp_segment(client_ip, port, client_port, srv_seq, srv_ack, 0x12, &[]);
            active_client = Some((client_ip, client_port, srv_seq.wrapping_add(1), srv_ack));
            continue;
        }

        // 2. Incoming HTTP request payload
        if !payload.is_empty() {
            let mut srv_seq = match active_client {
                Some((cip, cport, s, _)) if cip == client_ip && cport == client_port => s,
                _ => u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]),
            };

            let srv_ack = seg_seq.wrapping_add(payload.len() as u32);
            // ACK the request
            let _ = send_tcp_segment(client_ip, port, client_port, srv_seq, srv_ack, 0x10, &[]);

            let req_str = core::str::from_utf8(payload).unwrap_or("");
            let first_line = req_str.lines().next().unwrap_or("GET / HTTP/1.0");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("GET");
            let raw_path = parts.next().unwrap_or("/");
            let path = raw_path.split('?').next().unwrap_or(raw_path);

            reqs_served += 1;

            let (status, ctype, body) = if path == "/" || path == "/index.html" {
                ("200 OK", "text/html; charset=utf-8", build_dashboard_html(reqs_served))
            } else if path == "/api/status" {
                let (hu, hf, ht) = allocator::stats();
                let (du, dt_b, dc) = ramfs::disk_usage();
                let up_s = interrupts::ticks() / interrupts::TIMER_HZ;
                let json = format!(
                    "{{\"os\":\"ArnsOS\",\"version\":\"0.6.0\",\"uptime_s\":{},\"heap_used\":{},\"heap_free\":{},\"heap_total\":{},\"disk_used\":{},\"disk_total\":{},\"files\":{}}}",
                    up_s, hu, hf, ht, du, dt_b, dc
                );
                ("200 OK", "application/json", json.into_bytes())
            } else if let Some(fname) = path.strip_prefix("/files/") {
                if let Some(file_bytes) = ramfs::read(fname) {
                    ("200 OK", content_type_for(fname), file_bytes)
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
            vga_buffer::set_color(Color::LightGreen, Color::Black);
            println!(
                "  [{}.{}.{}.{}:{}] {} {} -> {} ({} B)",
                client_ip[0], client_ip[1], client_ip[2], client_ip[3],
                client_port, method, path, status, body.len()
            );
            vga_buffer::clear_color();

            // Stream response in 1400-byte MSS chunks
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

            // Close connection cleanly with FIN|ACK
            let _ = send_tcp_segment(client_ip, port, client_port, srv_seq, srv_ack, 0x11, &[]);
            active_client = None;
            continue;
        }

        // 3. Incoming FIN from client
        if (flags & 0x01) != 0 {
            let srv_seq = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
            let srv_ack = seg_seq.wrapping_add(1);
            let _ = send_tcp_segment(client_ip, port, client_port, srv_seq, srv_ack, 0x10, &[]);
            active_client = None;
        }
    }
}
