//! Networking shell commands (`net`, `dhcp`, `ping`, `nslookup`, `curl`, `speedtest`,
//! `browse`, `ftpd`, `sshd`, `httpd`, `torrent`).

use crate::println;

pub(super) fn try_net_cmd(cmd: &str, arg: &str) -> bool {
    match cmd {
        "net" | "ifconfig" => crate::net::print_info(),
        "dhcp" => crate::net::dhcp(),
        "curl" | "httpget" => crate::http::curl(arg),
        "speedtest" => crate::http::speedtest(arg),
        "browse" | "web" => crate::browser::start(arg),
        "torrent" => crate::net::torrent::run(arg),
        "ftpd" => {
            let port = arg.trim().parse::<u16>().unwrap_or(21);
            crate::ftpd::run(port);
        }
        "sshd" => {
            let port = arg.trim().parse::<u16>().unwrap_or(22);
            crate::sshd::run(port);
        }
        "httpd" => {
            let port = arg.parse::<u16>().unwrap_or(80);
            crate::httpd::run(port);
        }
        "ping" => {
            if arg.is_empty() {
                println!("Usage: ping <ip|hostname> (e.g. ping 10.0.2.2 or ping google.com)");
            } else {
                crate::net::ping(arg);
            }
        }
        "nslookup" => {
            if arg.is_empty() {
                println!("Usage: nslookup <domain> (e.g. nslookup google.com)");
            } else {
                match crate::net::dns_resolve(arg) {
                    Some(ip) => println!("{} -> {}.{}.{}.{}", arg, ip[0], ip[1], ip[2], ip[3]),
                    None => println!("DNS lookup failed for '{}'.", arg),
                }
            }
        }
        _ => return false,
    }
    true
}
