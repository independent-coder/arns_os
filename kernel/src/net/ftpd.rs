use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use pc_keyboard::{DecodedKey, HandleControl, KeyCode, Keyboard, ScancodeSet1, layouts};

use crate::net::{
    ETHERTYPE_ARP, ETHERTYPE_IPV4, IP_PROTO_TCP, handle_arp, learn_arp, nic_is_present, nic_recv,
    send_tcp_segment, summary,
};
use crate::vga_buffer::{self, Color};
use crate::{allocator, fat32, interrupts, println, ramfs, sound};

const PASV_DATA_PORT: u16 = 2122;

struct TcpConn {
    client_ip: [u8; 4],
    client_port: u16,
    srv_seq: u32,
    srv_ack: u32,
    rx_buf: Vec<u8>,
    established: bool,
}

enum PendingDataOp {
    None,
    Send {
        data: Vec<u8>,
        base_seq: Option<u32>,
        acked: usize,
        next_send: usize,
        last_tx_tick: u64,
    },
    Recv {
        path: String,
        in_fat: bool,
        chunks: Vec<Vec<u8>>,
        total_len: usize,
    },
}

pub struct FtpdServer {
    port: u16,
    ctrl: Option<TcpConn>,
    data: Option<TcpConn>,
    pasv_listening: bool,
    pending: PendingDataOp,
    in_fat: bool,
    arns_cwd: String,
    fat_cwd: String,
    rename_from: Option<String>,
    cmds_served: usize,
    last_cmd: String,
}

fn resolve_fat_path(cwd: &str, arg: &str) -> String {
    let raw = if arg.starts_with('/') {
        arg.to_string()
    } else if cwd.is_empty() || cwd == "/" {
        format!("/{}", arg)
    } else {
        format!("{}/{}", cwd.trim_end_matches('/'), arg)
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        String::from("/")
    } else {
        let mut out = String::new();
        for p in parts {
            out.push('/');
            out.push_str(p);
        }
        out
    }
}

impl FtpdServer {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            ctrl: None,
            data: None,
            pasv_listening: false,
            pending: PendingDataOp::None,
            in_fat: false,
            arns_cwd: String::new(),
            fat_cwd: String::from("/"),
            rename_from: None,
            cmds_served: 0,
            last_cmd: String::new(),
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn cmds_served(&self) -> usize {
        self.cmds_served
    }

    pub fn last_cmd(&self) -> &str {
        &self.last_cmd
    }

    fn send_ctrl(&mut self, msg: &str) {
        if let Some(c) = self.ctrl.as_mut() {
            let bytes = msg.as_bytes();
            let mut sent = 0;
            while sent < bytes.len() {
                let n = (bytes.len() - sent).min(1400);
                let _ = send_tcp_segment(
                    c.client_ip,
                    self.port,
                    c.client_port,
                    c.srv_seq,
                    c.srv_ack,
                    0x18,
                    &bytes[sent..sent + n],
                );
                c.srv_seq = c.srv_seq.wrapping_add(n as u32);
                sent += n;
            }
        }
    }

    fn flush_pending_send(&mut self) {
        if !matches!(self.data.as_ref(), Some(d) if d.established) {
            return;
        }
        if !matches!(self.pending, PendingDataOp::Send { .. }) {
            return;
        }
        const TX_WIN: usize = 24 * 1024; // 24 KiB sliding window (prevents QEMU SLIRP overflow)
        const RTO_TICKS: u64 = 15;       // 250 ms retransmit timeout @ 60 Hz

        let now = interrupts::ticks();
        let mut finished = false;
        let mut fin_info: Option<([u8; 4], u16, u32, u32)> = None;

        if let (Some(d), PendingDataOp::Send { data, base_seq, acked, next_send, last_tx_tick }) =
            (self.data.as_mut(), &mut self.pending)
        {
            let bs = *base_seq.get_or_insert(d.srv_seq);

            // Retransmit unacked window on timeout (Go-Back-N)
            if *next_send > *acked && now.wrapping_sub(*last_tx_tick) >= RTO_TICKS {
                *next_send = *acked;
            }

            // Transmit up to 8 segments (11.2 KiB) per poll within the sliding window
            let mut segs = 0usize;
            while *next_send < data.len() && (*next_send - *acked) < TX_WIN && segs < 8 {
                let n = (data.len() - *next_send).min(1400);
                let seq = bs.wrapping_add(*next_send as u32);
                let is_last = *next_send + n >= data.len();
                let flags = if is_last { 0x18 } else { 0x10 }; // PSH+ACK on last segment
                let _ = send_tcp_segment(
                    d.client_ip,
                    PASV_DATA_PORT,
                    d.client_port,
                    seq,
                    d.srv_ack,
                    flags,
                    &data[*next_send..*next_send + n],
                );
                *next_send += n;
                *last_tx_tick = now;
                d.srv_seq = bs.wrapping_add(*next_send as u32);
                segs += 1;
            }

            if *acked >= data.len() {
                finished = true;
                fin_info = Some((
                    d.client_ip,
                    d.client_port,
                    bs.wrapping_add(data.len() as u32),
                    d.srv_ack,
                ));
            }
        }

        if finished {
            if let Some((ip, cport, seq, ack)) = fin_info {
                let _ = send_tcp_segment(ip, PASV_DATA_PORT, cport, seq, ack, 0x11, &[]);
            }
            self.data = None;
            self.pasv_listening = false;
            self.pending = PendingDataOp::None;
            self.send_ctrl("226 Transfer complete.\r\n");
        }
    }

    fn build_list(&self) -> Vec<u8> {
        let now_dt = crate::rtc::read_datetime();
        let cur_year = now_dt.year;
        const UNKNOWN_LIST: &str = "Jan  1  2026";
        let mut out = String::new();
        if self.in_fat {
            if let Ok(entries) = fat32::list_dir(&self.fat_cwd) {
                for e in entries {
                    let dt_str = if e.mtime > 0 {
                        crate::rtc::DateTime::from_unix_secs(e.mtime).format_ftp_list(cur_year)
                    } else {
                        String::from(UNKNOWN_LIST)
                    };
                    if e.is_dir {
                        out.push_str(&format!(
                            "drwxr-xr-x 1 arns arns        0 {} {}\r\n",
                            dt_str, e.name
                        ));
                    } else {
                        out.push_str(&format!(
                            "-rw-r--r-- 1 arns arns {:>8} {} {}\r\n",
                            e.size, dt_str, e.name
                        ));
                    }
                }
            }
        } else {
            // Expose virtual /usb or /fat folder at root if a FAT32 volume is present
            if self.arns_cwd.is_empty() {
                let vols = fat32::list_volumes();
                if vols.iter().any(|v| v.device.starts_with("usb")) {
                    out.push_str(&format!("drwxr-xr-x 1 arns arns        0 {} usb\r\n", UNKNOWN_LIST));
                }
                if !vols.is_empty() {
                    out.push_str(&format!("drwxr-xr-x 1 arns arns        0 {} fat\r\n", UNKNOWN_LIST));
                }
            }
            for (name, size, is_dir) in ramfs::list_dir(&self.arns_cwd) {
                let full_k = ramfs::normalize_path(&self.arns_cwd, &name);
                let ts = ramfs::get_mtime(&full_k);
                let dt_str = if ts > 0 {
                    crate::rtc::DateTime::from_unix_secs(ts).format_ftp_list(cur_year)
                } else {
                    String::from(UNKNOWN_LIST)
                };
                if is_dir {
                    out.push_str(&format!(
                        "drwxr-xr-x 1 arns arns        0 {} {}\r\n",
                        dt_str, name
                    ));
                } else {
                    out.push_str(&format!(
                        "-rw-r--r-- 1 arns arns {:>8} {} {}\r\n",
                        size, dt_str, name
                    ));
                }
            }
        }
        out.into_bytes()
    }

    fn handle_ftp_line(&mut self, line: &str, verbose: bool) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        self.cmds_served += 1;
        self.last_cmd = trimmed.to_string();

        if verbose {
            vga_buffer::set_color(Color::LightGreen, Color::Black);
            println!("  [FTP] {}", trimmed);
            vga_buffer::clear_color();
        }

        let (cmd_raw, arg) = match trimmed.split_once(' ') {
            Some((c, a)) => (c, a.trim()),
            None => (trimmed, ""),
        };
        let cmd = cmd_raw.to_ascii_uppercase();

        match cmd.as_str() {
            "USER" => self.send_ctrl("331 Password required (any password accepted).\r\n"),
            "PASS" => self.send_ctrl("230 User logged in, proceed.\r\n"),
            "SYST" => self.send_ctrl("215 UNIX Type: L8\r\n"),
            "FEAT" => self.send_ctrl("211-Features:\r\n PASV\r\n EPSV\r\n SIZE\r\n MDTM\r\n MFMT\r\n UTF8\r\n211 End\r\n"),
            "OPTS" | "NOOP" | "TYPE" | "MODE" | "STRU" | "ALLO" | "SITE" => {
                self.send_ctrl("200 Command okay.\r\n");
            }
            "MDTM" => {
                if !self.in_fat && !arg.is_empty() {
                    let k = ramfs::normalize_path(&self.arns_cwd, arg);
                    let ts = ramfs::get_mtime(&k);
                    if ts > 0 {
                        let dt = crate::rtc::DateTime::from_unix_secs(ts);
                        self.send_ctrl(&format!("213 {}\r\n", dt.format_ftp_mdtm()));
                    } else {
                        self.send_ctrl("213 20260101000000\r\n");
                    }
                } else {
                    self.send_ctrl("213 20260101000000\r\n");
                }
            }
            "MFMT" => {
                // RFC draft-somers-ftp-mfxx: MFMT YYYYMMDDHHMMSS <pathname>
                if let Some((ts_str, path_raw)) = arg.split_once(' ') {
                    let path_trim = path_raw.trim();
                    if let Some(dt) = crate::rtc::DateTime::from_ftp_ymd(ts_str) {
                        if !self.in_fat && !path_trim.is_empty() {
                            let k = ramfs::normalize_path(&self.arns_cwd, path_trim);
                            ramfs::set_mtime(&k, dt.to_unix_secs());
                        }
                        self.send_ctrl(&format!("213 Modify={}; {}\r\n", dt.format_ftp_mdtm(), path_trim));
                    } else {
                        self.send_ctrl("501 Invalid timestamp format (expected YYYYMMDDHHMMSS).\r\n");
                    }
                } else {
                    self.send_ctrl("501 Usage: MFMT YYYYMMDDHHMMSS <file>\r\n");
                }
            }
            "REST" => {
                self.send_ctrl("350 Restarting at 0.\r\n");
            }
            "RNFR" => {
                if arg.is_empty() {
                    self.send_ctrl("501 Missing source filename.\r\n");
                } else {
                    self.rename_from = Some(arg.to_string());
                    self.send_ctrl("350 Ready for RNTO.\r\n");
                }
            }
            "RNTO" => {
                if let Some(old_name) = self.rename_from.take() {
                    let ok = if self.in_fat {
                        let old_p = resolve_fat_path(&self.fat_cwd, &old_name);
                        let new_p = resolve_fat_path(&self.fat_cwd, arg);
                        if let Ok(data) = fat32::read_file(&old_p) {
                            if fat32::write_file(&new_p, &data).is_ok() {
                                let _ = fat32::remove(&old_p);
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        let old_k = ramfs::normalize_path(&self.arns_cwd, &old_name);
                        let new_k = ramfs::normalize_path(&self.arns_cwd, arg);
                        ramfs::mv(&old_k, &new_k)
                    };
                    if ok {
                        self.send_ctrl("250 Rename successful.\r\n");
                    } else {
                        self.send_ctrl("550 Rename failed.\r\n");
                    }
                } else {
                    self.send_ctrl("503 Send RNFR first.\r\n");
                }
            }
            "RMD" | "XRMD" => {
                let ok = if self.in_fat {
                    fat32::remove(&resolve_fat_path(&self.fat_cwd, arg)).is_ok()
                } else {
                    let p = ramfs::normalize_path(&self.arns_cwd, arg);
                    ramfs::rmdir(&p).is_ok()
                };
                if ok {
                    self.send_ctrl("250 Directory removed.\r\n");
                } else {
                    self.send_ctrl("550 Remove directory failed.\r\n");
                }
            }
            "PWD" | "XPWD" => {
                let p = if !self.in_fat {
                    if self.arns_cwd.is_empty() {
                        String::from("/")
                    } else {
                        format!("/{}", self.arns_cwd)
                    }
                } else if self.fat_cwd == "/" {
                    String::from("/fat")
                } else {
                    format!("/fat{}", self.fat_cwd)
                };
                self.send_ctrl(&format!("257 \"{}\" is current directory.\r\n", p));
            }
            "CWD" => {
                if arg.is_empty() || arg == "/" {
                    self.in_fat = false;
                    self.arns_cwd.clear();
                    self.fat_cwd = String::from("/");
                    self.send_ctrl("250 Directory changed to / (ArnsFS).\r\n");
                } else if (arg == "usb" && !self.in_fat && self.arns_cwd.is_empty())
                    || arg == "/usb"
                    || arg.starts_with("/usb/")
                {
                    let vols = fat32::list_volumes();
                    if let Some(v) = vols.iter().find(|v| v.device.starts_with("usb")) {
                        let _ = fat32::mount(v.index);
                        let sub = arg.strip_prefix("/usb").unwrap_or("");
                        let p = if sub.is_empty() {
                            String::from("/")
                        } else {
                            resolve_fat_path("/", sub)
                        };
                        if fat32::list_dir(&p).is_ok() {
                            self.in_fat = true;
                            self.fat_cwd = p;
                            self.send_ctrl("250 Directory changed to USB FAT32.\r\n");
                        } else {
                            self.send_ctrl("550 Directory not found.\r\n");
                        }
                    } else {
                        self.send_ctrl("550 No USB FAT32 volume found.\r\n");
                    }
                } else if (arg == "fat" && !self.in_fat && self.arns_cwd.is_empty())
                    || arg == "/fat"
                    || arg.starts_with("/fat/")
                {
                    let sub = arg.strip_prefix("/fat").unwrap_or("");
                    let p = if sub.is_empty() {
                        String::from("/")
                    } else {
                        resolve_fat_path("/", sub)
                    };
                    if fat32::list_dir(&p).is_ok() {
                        self.in_fat = true;
                        self.fat_cwd = p;
                        self.send_ctrl("250 Directory changed to FAT32.\r\n");
                    } else {
                        self.send_ctrl("550 Directory not found.\r\n");
                    }
                } else if self.in_fat {
                    if arg == ".." && self.fat_cwd == "/" {
                        self.in_fat = false;
                        self.send_ctrl("250 Directory changed to /.\r\n");
                    } else {
                        let next = resolve_fat_path(&self.fat_cwd, arg);
                        if fat32::list_dir(&next).is_ok() {
                            self.fat_cwd = next;
                            self.send_ctrl("250 Directory changed.\r\n");
                        } else {
                            self.send_ctrl("550 Directory not found.\r\n");
                        }
                    }
                } else {
                    let next = ramfs::normalize_path(&self.arns_cwd, arg);
                    if ramfs::is_dir(&next) {
                        self.arns_cwd = next;
                        self.send_ctrl("250 Directory changed.\r\n");
                    } else {
                        self.send_ctrl("550 Directory not found.\r\n");
                    }
                }
            }
            "CDUP" => {
                if self.in_fat {
                    if self.fat_cwd == "/" {
                        self.in_fat = false;
                    } else {
                        self.fat_cwd = resolve_fat_path(&self.fat_cwd, "..");
                    }
                } else {
                    self.arns_cwd = ramfs::normalize_path(&self.arns_cwd, "..");
                }
                self.send_ctrl("250 OK.\r\n");
            }
            "PASV" => {
                let (_, _, _, ip, _, _) = summary();
                // Under QEMU SLIRP NAT (10.0.2.15), advertise 127.0.0.1 so WinSCP/FileZilla
                // on Windows connects to our hostfwd port localhost:2122!
                let adv = if ip == [10, 0, 2, 15] {
                    [127, 0, 0, 1]
                } else {
                    ip
                };
                self.pasv_listening = true;
                self.data = None;
                self.pending = PendingDataOp::None;
                let p1 = PASV_DATA_PORT >> 8;
                let p2 = PASV_DATA_PORT & 0xFF;
                self.send_ctrl(&format!(
                    "227 Entering Passive Mode ({},{},{},{},{},{}).\r\n",
                    adv[0], adv[1], adv[2], adv[3], p1, p2
                ));
            }
            "EPSV" => {
                self.pasv_listening = true;
                self.data = None;
                self.pending = PendingDataOp::None;
                self.send_ctrl(&format!(
                    "229 Entering Extended Passive Mode (|||{}|)\r\n",
                    PASV_DATA_PORT
                ));
            }
            "LIST" | "NLST" => {
                let listing = self.build_list();
                self.pending = PendingDataOp::Send {
                    data: listing,
                    base_seq: None,
                    acked: 0,
                    next_send: 0,
                    last_tx_tick: interrupts::ticks(),
                };
                self.send_ctrl("150 Opening ASCII mode data connection for file list.\r\n");
                self.flush_pending_send();
            }
            "SIZE" => {
                let sz = if self.in_fat {
                    let p = resolve_fat_path(&self.fat_cwd, arg);
                    fat32::read_file(&p).ok().map(|d| d.len())
                } else {
                    let p = ramfs::normalize_path(&self.arns_cwd, arg);
                    ramfs::read(&p).map(|d| d.len())
                };
                if let Some(n) = sz {
                    self.send_ctrl(&format!("213 {}\r\n", n));
                } else {
                    self.send_ctrl("550 File not found.\r\n");
                }
            }
            "RETR" => {
                let data_opt = if self.in_fat {
                    let p = resolve_fat_path(&self.fat_cwd, arg);
                    fat32::read_file(&p).ok()
                } else {
                    let p = ramfs::normalize_path(&self.arns_cwd, arg);
                    ramfs::read(&p)
                };
                if let Some(bytes) = data_opt {
                    self.pending = PendingDataOp::Send {
                        data: bytes,
                        base_seq: None,
                        acked: 0,
                        next_send: 0,
                        last_tx_tick: interrupts::ticks(),
                    };
                    self.send_ctrl("150 Opening BINARY mode data connection.\r\n");
                    self.flush_pending_send();
                } else {
                    self.send_ctrl("550 File not found.\r\n");
                }
            }
            "STOR" => {
                if arg.is_empty() {
                    self.send_ctrl("501 Missing filename.\r\n");
                } else {
                    let path = if self.in_fat {
                        resolve_fat_path(&self.fat_cwd, arg)
                    } else {
                        ramfs::normalize_path(&self.arns_cwd, arg)
                    };
                    self.pending = PendingDataOp::Recv {
                        path,
                        in_fat: self.in_fat,
                        chunks: Vec::new(),
                        total_len: 0,
                    };
                    self.send_ctrl("150 Ok to send data.\r\n");
                }
            }
            "DELE" => {
                let ok = if self.in_fat {
                    fat32::remove(&resolve_fat_path(&self.fat_cwd, arg)).is_ok()
                } else {
                    let p = ramfs::normalize_path(&self.arns_cwd, arg);
                    ramfs::remove(&p)
                };
                if ok {
                    self.send_ctrl("250 File deleted.\r\n");
                } else {
                    self.send_ctrl("550 Delete failed.\r\n");
                }
            }
            "MKD" | "XMKD" => {
                if arg.is_empty() {
                    self.send_ctrl("501 Missing directory name.\r\n");
                } else if self.in_fat {
                    let p = resolve_fat_path(&self.fat_cwd, arg);
                    if fat32::mkdir(&p).is_ok() {
                        self.send_ctrl(&format!("257 \"{}\" created.\r\n", p));
                    } else {
                        self.send_ctrl("550 Could not create directory.\r\n");
                    }
                } else {
                    let p = ramfs::normalize_path(&self.arns_cwd, arg);
                    if ramfs::mkdir(&p) {
                        self.send_ctrl(&format!("257 \"/{}\" created.\r\n", p));
                    } else {
                        self.send_ctrl("550 Could not create directory.\r\n");
                    }
                }
            }
            "QUIT" => {
                self.send_ctrl("221 Goodbye from ArnsOS FTPD.\r\n");
                if let Some(c) = self.ctrl.take() {
                    let _ = send_tcp_segment(
                        c.client_ip,
                        self.port,
                        c.client_port,
                        c.srv_seq,
                        c.srv_ack,
                        0x11,
                        &[],
                    );
                }
                self.data = None;
                self.pasv_listening = false;
                ramfs::sync();
            }
            _ => self.send_ctrl("502 Command not implemented.\r\n"),
        }
    }

    pub fn poll_packets(&mut self, max_packets: usize, verbose: bool) {
        let mut buf = [0u8; 2048];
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
            if et != ETHERTYPE_IPV4 || len < 34 {
                continue;
            }
            let ip_hdr = &buf[14..len];
            let ihl = ((ip_hdr[0] & 0x0F) as usize) * 4;
            let ip_end = (u16::from_be_bytes([ip_hdr[2], ip_hdr[3]]) as usize).min(ip_hdr.len());
            if ip_hdr[9] != IP_PROTO_TCP || ip_end < ihl + 20 {
                continue;
            }
            let client_ip = [ip_hdr[12], ip_hdr[13], ip_hdr[14], ip_hdr[15]];
            learn_arp(client_ip, src_mac);

            let tcp = &ip_hdr[ihl..ip_end];
            let client_port = u16::from_be_bytes([tcp[0], tcp[1]]);
            let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
            let seg_seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
            let data_off = ((tcp[12] >> 4) as usize) * 4;
            if data_off > tcp.len() {
                continue;
            }
            let flags = tcp[13];
            let payload = &tcp[data_off..];

            // --- Control Port (21) ---
            if dst_port == self.port {
                if (flags & 0x02) != 0 && (flags & 0x10) == 0 {
                    let srv_seq = 0x6100_0000u32 ^ (unsafe { core::arch::x86_64::_rdtsc() } as u32);
                    let srv_ack = seg_seq.wrapping_add(1);
                    let _ = send_tcp_segment(client_ip, self.port, client_port, srv_seq, srv_ack, 0x12, &[]);
                    self.ctrl = Some(TcpConn {
                        client_ip,
                        client_port,
                        srv_seq: srv_seq.wrapping_add(1),
                        srv_ack,
                        rx_buf: Vec::new(),
                        established: true,
                    });
                    self.in_fat = false;
                    self.arns_cwd.clear();
                    self.fat_cwd = String::from("/");
                    self.send_ctrl(concat!("220 ArnsOS v", env!("CARGO_PKG_VERSION"), " FTP Server Ready.\r\n"));
                    continue;
                }

                if !payload.is_empty() {
                    let mut lines = Vec::new();
                    if let Some(c) = self.ctrl.as_mut() {
                        if c.client_ip == client_ip && c.client_port == client_port {
                            if seg_seq == c.srv_ack {
                                c.rx_buf.extend_from_slice(payload);
                                c.srv_ack = c.srv_ack.wrapping_add(payload.len() as u32);
                            }
                            let _ = send_tcp_segment(
                                client_ip,
                                self.port,
                                client_port,
                                c.srv_seq,
                                c.srv_ack,
                                0x10,
                                &[],
                            );
                            while let Some(pos) = c.rx_buf.iter().position(|&b| b == b'\n') {
                                let line = String::from_utf8_lossy(&c.rx_buf[..pos]).to_string();
                                c.rx_buf.drain(..=pos);
                                lines.push(line);
                            }
                        }
                    }
                    for l in lines {
                        self.handle_ftp_line(&l, verbose);
                    }
                    continue;
                }

                if (flags & 0x01) != 0 {
                    let is_cur = matches!(
                        self.ctrl.as_ref(),
                        Some(c) if c.client_ip == client_ip && c.client_port == client_port
                    );
                    if is_cur {
                        if let Some(c) = self.ctrl.take() {
                            let _ = send_tcp_segment(
                                client_ip,
                                self.port,
                                client_port,
                                c.srv_seq,
                                seg_seq.wrapping_add(1),
                                0x11,
                                &[],
                            );
                        }
                    } else {
                        // Ignore stale FIN from a previous control connection without killing the active one!
                        let srv_seq = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
                        let _ = send_tcp_segment(
                            client_ip,
                            self.port,
                            client_port,
                            srv_seq,
                            seg_seq.wrapping_add(1),
                            0x10,
                            &[],
                        );
                    }
                }
                continue;
            }

            // --- PASV Data Port (2122) ---
            if dst_port == PASV_DATA_PORT && (self.pasv_listening || self.data.is_some()) {
                if (flags & 0x02) != 0 && (flags & 0x10) == 0 {
                    let srv_seq = 0x6200_0000u32 ^ (unsafe { core::arch::x86_64::_rdtsc() } as u32);
                    let srv_ack = seg_seq.wrapping_add(1);
                    let _ = send_tcp_segment(
                        client_ip,
                        PASV_DATA_PORT,
                        client_port,
                        srv_seq,
                        srv_ack,
                        0x12,
                        &[],
                    );
                    self.data = Some(TcpConn {
                        client_ip,
                        client_port,
                        srv_seq: srv_seq.wrapping_add(1),
                        srv_ack,
                        rx_buf: Vec::new(),
                        established: false,
                    });
                    continue;
                }

                // Complete 3-way handshake & process client ACKs for sliding-window LIST/RETR sends!
                if (flags & 0x10) != 0 && payload.is_empty() && (flags & 0x01) == 0 {
                    let seg_ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
                    if let Some(d) = self.data.as_mut() {
                        if d.client_ip == client_ip && d.client_port == client_port {
                            if !d.established {
                                d.established = true;
                            } else if let PendingDataOp::Send {
                                data,
                                base_seq: Some(bs),
                                acked,
                                last_tx_tick,
                                ..
                            } = &mut self.pending
                            {
                                let adv = seg_ack.wrapping_sub(*bs) as usize;
                                if adv > *acked && adv <= data.len() {
                                    *acked = adv;
                                    *last_tx_tick = interrupts::ticks();
                                }
                            }
                        }
                    }
                    self.flush_pending_send();
                    continue;
                }

                if !payload.is_empty() {
                    if let Some(d) = self.data.as_mut() {
                        if d.client_ip == client_ip && d.client_port == client_port {
                            // Accept exact or partially-overlapping TCP retransmissions (RFC 793)
                            let overlap = d.srv_ack.wrapping_sub(seg_seq) as i32;
                            if overlap >= 0 && (overlap as usize) < payload.len() {
                                let new_bytes = &payload[overlap as usize..];
                                d.srv_ack = d.srv_ack.wrapping_add(new_bytes.len() as u32);
                                if let PendingDataOp::Recv {
                                    ref mut chunks,
                                    ref mut total_len,
                                    ..
                                } = self.pending
                                {
                                    // Append into fixed 256 KiB chunks -> ZERO 16->32 MiB Vec realloc pauses!
                                    const CHUNK_CAP: usize = 256 * 1024;
                                    let mut rem = new_bytes;
                                    while !rem.is_empty() {
                                        let need_new = match chunks.last() {
                                            Some(last) => last.len() >= CHUNK_CAP,
                                            None => true,
                                        };
                                        if need_new {
                                            let (_, heap_free, _) = allocator::stats();
                                            if heap_free <= 16 * 1024 * 1024 {
                                                break;
                                            }
                                            chunks.push(Vec::with_capacity(CHUNK_CAP));
                                        }
                                        let last = chunks.last_mut().unwrap();
                                        let take = rem.len().min(CHUNK_CAP - last.len());
                                        last.extend_from_slice(&rem[..take]);
                                        *total_len += take;
                                        rem = &rem[take..];
                                    }
                                }
                            }
                            let _ = send_tcp_segment(
                                client_ip,
                                PASV_DATA_PORT,
                                client_port,
                                d.srv_seq,
                                d.srv_ack,
                                0x10,
                                &[],
                            );
                        }
                    }
                }

                if (flags & 0x01) != 0 {
                    // Ignore stale FINs from previous closed data connections
                    let is_cur = matches!(
                        self.data.as_ref(),
                        Some(d) if d.client_ip == client_ip && d.client_port == client_port
                    );
                    if !is_cur {
                        let srv_seq = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
                        let _ = send_tcp_segment(
                            client_ip,
                            PASV_DATA_PORT,
                            client_port,
                            srv_seq,
                            seg_seq.wrapping_add(1),
                            0x10,
                            &[],
                        );
                        continue;
                    }
                    let fin_seq = seg_seq.wrapping_add(payload.len() as u32);
                    let fin_in_order = matches!(self.data.as_ref(), Some(d) if d.srv_ack == fin_seq);
                    if !fin_in_order {
                        // Out-of-order FIN (earlier segment was dropped): dup-ACK and wait for retransmit!
                        if let Some(d) = self.data.as_ref() {
                            let _ = send_tcp_segment(
                                client_ip,
                                PASV_DATA_PORT,
                                client_port,
                                d.srv_seq,
                                d.srv_ack,
                                0x10,
                                &[],
                            );
                        }
                        continue;
                    }
                    if let Some(d) = self.data.take() {
                        let fin_ack = d.srv_ack.wrapping_add(1);
                        let _ = send_tcp_segment(
                            client_ip,
                            PASV_DATA_PORT,
                            client_port,
                            d.srv_seq,
                            fin_ack,
                            0x11,
                            &[],
                        );
                    }
                    self.pasv_listening = false;
                    if let PendingDataOp::Recv {
                        path,
                        in_fat,
                        chunks,
                        total_len,
                    } = core::mem::replace(&mut self.pending, PendingDataOp::None)
                    {
                        if in_fat {
                            let mut buf = Vec::with_capacity(total_len);
                            for ch in chunks {
                                buf.extend_from_slice(&ch);
                            }
                            if fat32::write_file(&path, &buf).is_ok() {
                                if verbose {
                                    println!("  [FTP] Saved FAT32 '{}' ({})", path, crate::shell::fmt_size(buf.len() as u64));
                                }
                                self.send_ctrl("226 Transfer complete.\r\n");
                            } else {
                                self.send_ctrl("451 Write failed.\r\n");
                            }
                        } else {
                            // True zero-copy chunked insert (0 extra RAM allocated even for 2+ GiB 4K videos!);
                            // autosave/sync streams chunks directly to AHCI disk and frees all RAM immediately.
                            ramfs::write_chunks_nosync(&path, chunks, total_len);
                            if verbose {
                                println!("  [FTP] Saved '{}' ({})", path, crate::shell::fmt_size(total_len as u64));
                            }
                            self.send_ctrl("226 Transfer complete.\r\n");
                        }
                    }
                }
            }
        }
        self.flush_pending_send();
    }
}

/// Run the interactive ArnsOS FTP Server on `port` (default 21) until Esc/Q is pressed.
pub fn run(port: u16) {
    if !nic_is_present() {
        println!("No Ethernet NIC detected.");
        return;
    }
    let (_, _, _, ip, _, _) = summary();
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!(
        "=== ArnsFTPD Server Listening on {}.{}.{}.{}:{} (PASV :{}) ===",
        ip[0], ip[1], ip[2], ip[3], port, PASV_DATA_PORT
    );
    vga_buffer::set_color(Color::Yellow, Color::Black);
    println!("  -> QEMU: connect FileZilla / ftp to localhost:2121 (any user/pass)");
    println!("  -> Tip: use 'service start ftpd' to run it in the background!");
    println!("  -> Press Esc or Q to stop.\n");
    vga_buffer::clear_color();

    let mut kb = Keyboard::new(
        ScancodeSet1::new(),
        layouts::Us104Key,
        HandleControl::Ignore,
    );
    let mut server = FtpdServer::new(port);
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
                    if matches!(
                        key,
                        DecodedKey::RawKey(KeyCode::Escape)
                            | DecodedKey::Unicode('\x1b' | 'q' | 'Q')
                    ) {
                        ramfs::sync();
                        println!("ArnsFTPD stopped ({} commands served, disk synced).", server.cmds_served());
                        return;
                    }
                }
            }
        }
        server.poll_packets(64, true);
        core::hint::spin_loop();
    }
}
