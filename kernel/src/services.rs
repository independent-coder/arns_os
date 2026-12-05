use alloc::format;
use alloc::string::String;
use spin::Mutex;

use crate::ftpd::FtpdServer;
use crate::httpd::HttpdServer;
use crate::sshd::SshdServer;
use crate::net::{ETHERTYPE_ARP, handle_arp, nic_is_present, nic_recv, summary};
use crate::vga_buffer::{self, Color};
use crate::{interrupts, println, ramfs};

struct ServiceManager {
    // 1. Background HTTP Web Control Center
    httpd: Option<HttpdServer>,
    httpd_started_tick: u64,
    // 2. Background FTP Server (TCP :21 + PASV :2122)
    ftpd: Option<FtpdServer>,
    ftpd_started_tick: u64,
    // 3. Background SSH-2 Server (TCP :22)
    sshd: Option<SshdServer>,
    sshd_started_tick: u64,
    // 3. Background ARP responder (keeps host reachable when httpd/ftpd are stopped)
    netd_running: bool,
    netd_started_tick: u64,
    netd_arp_replies: usize,
    // 4. Periodic ArnsFS disk sync (every 60s)
    autosave_running: bool,
    autosave_started_tick: u64,
    autosave_last_sync_tick: u64,
    autosave_syncs: usize,
}

impl ServiceManager {
    const fn new() -> Self {
        Self {
            httpd: None,
            httpd_started_tick: 0,
            ftpd: None,
            ftpd_started_tick: 0,
            sshd: None,
            sshd_started_tick: 0,
            netd_running: false,
            netd_started_tick: 0,
            netd_arp_replies: 0,
            autosave_running: false,
            autosave_started_tick: 0,
            autosave_last_sync_tick: 0,
            autosave_syncs: 0,
        }
    }
}

static MGR: Mutex<ServiceManager> = Mutex::new(ServiceManager::new());

/// Cooperative background tick called from `hlt_loop()` on every timer tick (60 Hz).
pub fn poll() {
    let Some(mut mgr) = MGR.try_lock() else {
        return;
    };

    // 1. Background HTTP / FTP servers (drains up to 32 NIC frames per tick)
    if let Some(srv) = mgr.httpd.as_mut() {
        srv.poll_packets(32, false);
    } else if let Some(srv) = mgr.ftpd.as_mut() {
        srv.poll_packets(32, false);
    } else if let Some(srv) = mgr.sshd.as_mut() {
        srv.poll_packets(32, false);
    } else if mgr.netd_running && nic_is_present() {
        // 2. Background ARP responder when httpd/ftpd aren't owning the RX ring
        let mut buf = [0u8; 256];
        for _ in 0..8 {
            let Some(len) = nic_recv(&mut buf) else {
                break;
            };
            if len >= 14 && u16::from_be_bytes([buf[12], buf[13]]) == ETHERTYPE_ARP {
                handle_arp(&buf[14..len]);
                mgr.netd_arp_replies += 1;
            }
        }
    }

    // 3. Periodic ArnsFS disk sync (every 60 seconds)
    if mgr.autosave_running {
        let now = interrupts::ticks();
        if now.wrapping_sub(mgr.autosave_last_sync_tick) >= interrupts::TIMER_HZ * 60 {
            mgr.autosave_last_sync_tick = now;
            ramfs::sync();
            mgr.autosave_syncs += 1;
        }
    }
}

pub fn start(name: &str, arg: Option<&str>) -> Result<String, &'static str> {
    let mut mgr = MGR.lock();
    let now = interrupts::ticks();
    match name {
        "httpd" => {
            if !nic_is_present() {
                return Err("No Ethernet NIC detected.");
            }
            if mgr.httpd.is_some() {
                return Err("Service 'httpd' is already running.");
            }
            let port = arg.and_then(|s| s.parse::<u16>().ok()).unwrap_or(80);
            mgr.httpd = Some(HttpdServer::new(port));
            mgr.httpd_started_tick = now;
            let (_, _, _, ip, _, _) = summary();
            Ok(format!(
                "Started 'httpd' in background on {}.{}.{}.{}:{} (QEMU: http://localhost:8080)",
                ip[0], ip[1], ip[2], ip[3], port
            ))
        }
        "ftpd" => {
            if !nic_is_present() {
                return Err("No Ethernet NIC detected.");
            }
            if mgr.ftpd.is_some() {
                return Err("Service 'ftpd' is already running.");
            }
            let port = arg.and_then(|s| s.parse::<u16>().ok()).unwrap_or(21);
            mgr.ftpd = Some(FtpdServer::new(port));
            mgr.ftpd_started_tick = now;
            let (_, _, _, ip, _, _) = summary();
            Ok(format!(
                "Started 'ftpd' in background on {}.{}.{}.{}:{} (QEMU: localhost:2121)",
                ip[0], ip[1], ip[2], ip[3], port
            ))
        }
        "sshd" => {
            if !nic_is_present() {
                return Err("No Ethernet NIC detected.");
            }
            if mgr.sshd.is_some() {
                return Err("Service 'sshd' is already running.");
            }
            let port = arg.and_then(|s| s.parse::<u16>().ok()).unwrap_or(22);
            mgr.sshd = Some(SshdServer::new(port));
            mgr.sshd_started_tick = now;
            let (_, _, _, ip, _, _) = summary();
            Ok(format!(
                "Started 'sshd' in background on {}.{}.{}.{}:{} (QEMU: ssh -p 2222 arns@localhost)",
                ip[0], ip[1], ip[2], ip[3], port
            ))
        }
        "netd" => {
            if !nic_is_present() {
                return Err("No Ethernet NIC detected.");
            }
            if mgr.netd_running {
                return Err("Service 'netd' is already running.");
            }
            mgr.netd_running = true;
            mgr.netd_started_tick = now;
            Ok(String::from("Started 'netd' (background ARP responder)."))
        }
        "autosave" => {
            if mgr.autosave_running {
                return Err("Service 'autosave' is already running.");
            }
            mgr.autosave_running = true;
            mgr.autosave_started_tick = now;
            mgr.autosave_last_sync_tick = now;
            Ok(String::from("Started 'autosave' (ArnsFS sync every 60s)."))
        }
        _ => Err("Unknown service. Available: httpd, ftpd, sshd, netd, autosave"),
    }
}

pub fn stop(name: &str) -> Result<String, &'static str> {
    let mut mgr = MGR.lock();
    match name {
        "httpd" => {
            if let Some(srv) = mgr.httpd.take() {
                Ok(format!(
                    "Stopped 'httpd' ({} requests served).",
                    srv.reqs_served()
                ))
            } else {
                Err("Service 'httpd' is not running.")
            }
        }
        "ftpd" => {
            if let Some(srv) = mgr.ftpd.take() {
                Ok(format!(
                    "Stopped 'ftpd' ({} commands served).",
                    srv.cmds_served()
                ))
            } else {
                Err("Service 'ftpd' is not running.")
            }
        }
        "sshd" => {
            if let Some(srv) = mgr.sshd.take() {
                Ok(format!(
                    "Stopped 'sshd' ({} session(s) served).",
                    srv.sessions_served()
                ))
            } else {
                Err("Service 'sshd' is not running.")
            }
        }
        "netd" => {
            if mgr.netd_running {
                mgr.netd_running = false;
                Ok(format!(
                    "Stopped 'netd' ({} ARP replies).",
                    mgr.netd_arp_replies
                ))
            } else {
                Err("Service 'netd' is not running.")
            }
        }
        "autosave" => {
            if mgr.autosave_running {
                mgr.autosave_running = false;
                Ok(format!(
                    "Stopped 'autosave' ({} disk syncs).",
                    mgr.autosave_syncs
                ))
            } else {
                Err("Service 'autosave' is not running.")
            }
        }
        _ => Err("Unknown service. Available: httpd, ftpd, sshd, netd, autosave"),
    }
}

pub fn restart(name: &str, arg: Option<&str>) -> Result<String, &'static str> {
    let _ = stop(name);
    start(name, arg)
}

pub fn list() {
    let mgr = MGR.lock();
    let now = interrupts::ticks();

    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("SERVICE      STATE      UPTIME   INFO");
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("------------------------------------------------------------------");
    vga_buffer::clear_color();

    // httpd
    if let Some(srv) = mgr.httpd.as_ref() {
        let up = now.wrapping_sub(mgr.httpd_started_tick) / interrupts::TIMER_HZ;
        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!(
            "httpd        RUNNING    {:>5}s   port {} | {} reqs",
            up,
            srv.port(),
            srv.reqs_served()
        );
    } else {
        vga_buffer::set_color(Color::LightGray, Color::Black);
        println!("httpd        STOPPED        -    Web Control Center (TCP :80)");
    }

    // ftpd
    if let Some(srv) = mgr.ftpd.as_ref() {
        let up = now.wrapping_sub(mgr.ftpd_started_tick) / interrupts::TIMER_HZ;
        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!(
            "ftpd         RUNNING    {:>5}s   port {} | {} cmds",
            up,
            srv.port(),
            srv.cmds_served()
        );
    } else {
        vga_buffer::set_color(Color::LightGray, Color::Black);
        println!("ftpd         STOPPED        -    FTP Server (TCP :21, PASV :2122)");
    }

    // sshd
    if let Some(srv) = mgr.sshd.as_ref() {
        let up = now.wrapping_sub(mgr.sshd_started_tick) / interrupts::TIMER_HZ;
        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!(
            "sshd         RUNNING    {:>5}s   port {} | {} sessions",
            up,
            srv.port(),
            srv.sessions_served()
        );
    } else {
        vga_buffer::set_color(Color::LightGray, Color::Black);
        println!("sshd         STOPPED        -    SSH-2 Server (TCP :22)");
    }

    // netd
    if mgr.netd_running {
        let up = now.wrapping_sub(mgr.netd_started_tick) / interrupts::TIMER_HZ;
        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!(
            "netd         RUNNING    {:>5}s   {} ARP replies",
            up, mgr.netd_arp_replies
        );
    } else {
        vga_buffer::set_color(Color::LightGray, Color::Black);
        println!("netd         STOPPED        -    Background ARP responder");
    }

    // autosave
    if mgr.autosave_running {
        let up = now.wrapping_sub(mgr.autosave_started_tick) / interrupts::TIMER_HZ;
        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!(
            "autosave     RUNNING    {:>5}s   {} disk syncs (60s interval)",
            up, mgr.autosave_syncs
        );
    } else {
        vga_buffer::set_color(Color::LightGray, Color::Black);
        println!("autosave     STOPPED        -    Periodic ArnsFS disk sync (60s)");
    }

    vga_buffer::clear_color();
}

pub fn status(name: &str) {
    let mgr = MGR.lock();
    let now = interrupts::ticks();
    match name {
        "httpd" => {
            if let Some(srv) = mgr.httpd.as_ref() {
                let up = now.wrapping_sub(mgr.httpd_started_tick) / interrupts::TIMER_HZ;
                let (_, _, _, ip, _, _) = summary();
                println!("Service  : httpd (RUNNING)");
                println!("Listen   : {}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], srv.port());
                println!("Uptime   : {}s", up);
                println!("Requests : {}", srv.reqs_served());
                if !srv.last_req().is_empty() {
                    println!("Last Req : {}", srv.last_req());
                }
            } else {
                println!("Service  : httpd (STOPPED)");
            }
        }
        "ftpd" => {
            if let Some(srv) = mgr.ftpd.as_ref() {
                let up = now.wrapping_sub(mgr.ftpd_started_tick) / interrupts::TIMER_HZ;
                let (_, _, _, ip, _, _) = summary();
                println!("Service  : ftpd (RUNNING)");
                println!("Listen   : {}.{}.{}.{}:{} (PASV :2122)", ip[0], ip[1], ip[2], ip[3], srv.port());
                println!("Uptime   : {}s", up);
                println!("Commands : {}", srv.cmds_served());
                if !srv.last_cmd().is_empty() {
                    println!("Last Cmd : {}", srv.last_cmd());
                }
            } else {
                println!("Service  : ftpd (STOPPED)");
            }
        }
        "sshd" => {
            if let Some(srv) = mgr.sshd.as_ref() {
                let up = now.wrapping_sub(mgr.sshd_started_tick) / interrupts::TIMER_HZ;
                let (_, _, _, ip, _, _) = summary();
                println!("Service  : sshd (RUNNING)");
                println!("Listen   : {}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], srv.port());
                println!("Uptime   : {}s", up);
                println!("Sessions : {}", srv.sessions_served());
            } else {
                println!("Service  : sshd (STOPPED)");
            }
        }
        "netd" => {
            if mgr.netd_running {
                let up = now.wrapping_sub(mgr.netd_started_tick) / interrupts::TIMER_HZ;
                println!("Service  : netd (RUNNING)");
                println!("Uptime   : {}s", up);
                println!("ARP sent : {}", mgr.netd_arp_replies);
            } else {
                println!("Service  : netd (STOPPED)");
            }
        }
        "autosave" => {
            if mgr.autosave_running {
                let up = now.wrapping_sub(mgr.autosave_started_tick) / interrupts::TIMER_HZ;
                println!("Service  : autosave (RUNNING)");
                println!("Uptime   : {}s", up);
                println!("Syncs    : {} (every 60s)", mgr.autosave_syncs);
            } else {
                println!("Service  : autosave (STOPPED)");
            }
        }
        _ => println!("Unknown service '{}'. Available: httpd, ftpd, sshd, netd, autosave", name),
    }
}
