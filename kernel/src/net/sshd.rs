//! Pure-Rust `#![no_std]` SSH-2 Server (`ArnsSSHD`) for ArnsOS.
//!
//! Implements RFC 4251–4254 + RFC 5656 + RFC 4344 + RFC 6668:
//! - Key Exchange : `ecdh-sha2-nistp256` (P-256 ECDH + SHA-256)
//! - Host Key     : `ecdsa-sha2-nistp256` (P-256 ECDSA)
//! - Cipher       : `aes128-ctr`
//! - MAC          : `hmac-sha2-256`
//! - Auth         : `none` / `password`
//! - Channels     : interactive `shell` (PTY) and single-command `exec`

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use p256::ecdh::diffie_hellman;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use pc_keyboard::{DecodedKey, HandleControl, KeyCode, Keyboard, ScancodeSet1, layouts};
use sha2::{Digest, Sha256};

use crate::net::{
    ETHERTYPE_ARP, ETHERTYPE_IPV4, handle_arp, nic_is_present, nic_recv, send_tcp_segment, summary,
};
use crate::vga_buffer::{self, Color};
use crate::{interrupts, println, rtc, shell, sound};

type Aes128Ctr = ctr::Ctr128BE<Aes128>;
type HmacSha256 = Hmac<Sha256>;

const SERVER_BANNER: &[u8] = concat!("SSH-2.0-ArnsOS_", env!("CARGO_PKG_VERSION")).as_bytes();
const TCP_MSS: usize = 1380;

// SSH-2 Message Numbers
const SSH_MSG_DISCONNECT: u8 = 1;
const SSH_MSG_IGNORE: u8 = 2;
const SSH_MSG_UNIMPLEMENTED: u8 = 3;
const SSH_MSG_DEBUG: u8 = 4;
const SSH_MSG_SERVICE_REQUEST: u8 = 5;
const SSH_MSG_SERVICE_ACCEPT: u8 = 6;
const SSH_MSG_KEXINIT: u8 = 20;
const SSH_MSG_NEWKEYS: u8 = 21;
const SSH_MSG_KEX_ECDH_INIT: u8 = 30;
const SSH_MSG_KEX_ECDH_REPLY: u8 = 31;
const SSH_MSG_USERAUTH_REQUEST: u8 = 50;
const SSH_MSG_USERAUTH_FAILURE: u8 = 51;
const SSH_MSG_USERAUTH_SUCCESS: u8 = 52;
const SSH_MSG_GLOBAL_REQUEST: u8 = 80;
const SSH_MSG_REQUEST_FAILURE: u8 = 82;
const SSH_MSG_CHANNEL_OPEN: u8 = 90;
const SSH_MSG_CHANNEL_OPEN_CONFIRMATION: u8 = 91;
const SSH_MSG_CHANNEL_WINDOW_ADJUST: u8 = 93;
const SSH_MSG_CHANNEL_DATA: u8 = 94;
const SSH_MSG_CHANNEL_EOF: u8 = 96;
const SSH_MSG_CHANNEL_CLOSE: u8 = 97;
const SSH_MSG_CHANNEL_REQUEST: u8 = 98;
const SSH_MSG_CHANNEL_SUCCESS: u8 = 99;
const SSH_MSG_CHANNEL_FAILURE: u8 = 100;

/// Simple xorshift64* PRNG seeded from TSC, PIT ticks, and RTC.
struct FastRng {
    state: u64,
}

impl FastRng {
    fn new(salt: u64) -> Self {
        let tsc = unsafe { core::arch::x86_64::_rdtsc() };
        let dt = rtc::read_datetime();
        let rtc_seed = ((dt.year as u64) << 40)
            ^ ((dt.month as u64) << 32)
            ^ ((dt.day as u64) << 24)
            ^ ((dt.hour as u64) << 16)
            ^ ((dt.minute as u64) << 8)
            ^ (dt.second as u64);
        let mut s = tsc ^ interrupts::ticks().wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ rtc_seed ^ salt;
        if s == 0 {
            s = 0xDEAD_BEEF_CAFE_BABEu64;
        }
        Self { state: s }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1Du64)
    }

    fn fill_bytes(&mut self, out: &mut [u8]) {
        let mut i = 0;
        while i < out.len() {
            let v = self.next_u64().to_le_bytes();
            let take = (out.len() - i).min(8);
            out[i..i + take].copy_from_slice(&v[..take]);
            i += take;
        }
    }

    fn gen_p256_secret(&mut self) -> SecretKey {
        loop {
            let mut raw = [0u8; 32];
            self.fill_bytes(&mut raw);
            if let Ok(sk) = SecretKey::from_slice(&raw) {
                return sk;
            }
        }
    }
}

// --- SSH Wire Encoding / Decoding Helpers (RFC 4251 §5) ---

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_str(out: &mut Vec<u8>, data: &[u8]) {
    put_u32(out, data.len() as u32);
    out.extend_from_slice(data);
}

fn put_mpint(out: &mut Vec<u8>, big_endian_unsigned: &[u8]) {
    let mut start = 0;
    while start < big_endian_unsigned.len() && big_endian_unsigned[start] == 0 {
        start += 1;
    }
    let trimmed = &big_endian_unsigned[start..];
    if trimmed.is_empty() {
        put_u32(out, 0);
        return;
    }
    if (trimmed[0] & 0x80) != 0 {
        put_u32(out, (trimmed.len() + 1) as u32);
        out.push(0);
        out.extend_from_slice(trimmed);
    } else {
        put_u32(out, trimmed.len() as u32);
        out.extend_from_slice(trimmed);
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_u8(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn read_bool(&mut self) -> Option<bool> {
        Some(self.read_u8()? != 0)
    }

    fn read_u32(&mut self) -> Option<u32> {
        let s = self.buf.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_bytes(&mut self) -> Option<&'a [u8]> {
        let len = self.read_u32()? as usize;
        let s = self.buf.get(self.pos..self.pos + len)?;
        self.pos += len;
        Some(s)
    }

    fn read_str(&mut self) -> Option<&'a str> {
        core::str::from_utf8(self.read_bytes()?).ok()
    }
}

/// Derive an SSH key of `needed` bytes (RFC 4253 §7.2).
fn derive_key(k_mpint: &[u8], h: &[u8; 32], letter: u8, session_id: &[u8; 32], needed: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(needed + 32);
    let mut hasher = Sha256::new();
    hasher.update(k_mpint);
    hasher.update(h);
    hasher.update([letter]);
    hasher.update(session_id);
    out.extend_from_slice(&hasher.finalize());
    while out.len() < needed {
        let mut h2 = Sha256::new();
        h2.update(k_mpint);
        h2.update(h);
        h2.update(&out);
        out.extend_from_slice(&h2.finalize());
    }
    out.truncate(needed);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SshStage {
    Banner,
    KexInit,
    KexEcdh,
    NewKeys,
    Active,
}

struct PendingKeys {
    iv_c2s: [u8; 16],
    iv_s2c: [u8; 16],
    enc_c2s: [u8; 16],
    enc_s2c: [u8; 16],
    mac_c2s: [u8; 32],
    mac_s2c: [u8; 32],
}

struct SshConn {
    client_ip: [u8; 4],
    client_port: u16,
    srv_seq: u32,
    srv_ack: u32,
    rx_buf: Vec<u8>,
    banner_sent: bool,
    stage: SshStage,

    // SSH protocol state
    v_c: Vec<u8>,
    i_c: Vec<u8>,
    i_s: Vec<u8>,
    session_id: Option<[u8; 32]>,
    pending_keys: Option<PendingKeys>,

    // Transport encryption/MAC
    c2s_cipher: Option<Aes128Ctr>,
    s2c_cipher: Option<Aes128Ctr>,
    c2s_mac: Option<[u8; 32]>,
    s2c_mac: Option<[u8; 32]>,
    seq_c2s: u32,
    seq_s2c: u32,
    /// When encrypted, we decrypt the first 4 bytes once to learn `packet_length`.
    decrypted_hdr: Option<[u8; 4]>,

    // Auth & Channel
    authed: bool,
    username: String,
    chan_open: bool,
    client_chan: u32,
    pty_active: bool,
    shell_active: bool,
    line_buf: String,
}

impl SshConn {
    fn new(client_ip: [u8; 4], client_port: u16, srv_seq: u32, srv_ack: u32) -> Self {
        Self {
            client_ip,
            client_port,
            srv_seq,
            srv_ack,
            rx_buf: Vec::with_capacity(4096),
            banner_sent: false,
            stage: SshStage::Banner,
            v_c: Vec::new(),
            i_c: Vec::new(),
            i_s: Vec::new(),
            session_id: None,
            pending_keys: None,
            c2s_cipher: None,
            s2c_cipher: None,
            c2s_mac: None,
            s2c_mac: None,
            seq_c2s: 0,
            seq_s2c: 0,
            decrypted_hdr: None,
            authed: false,
            username: String::new(),
            chan_open: false,
            client_chan: 0,
            pty_active: false,
            shell_active: false,
            line_buf: String::new(),
        }
    }

    fn send_raw(&mut self, port: u16, data: &[u8]) {
        let mut off = 0;
        while off < data.len() {
            let end = (off + TCP_MSS).min(data.len());
            let chunk = &data[off..end];
            let flags = if end == data.len() { 0x18 } else { 0x10 }; // PSH+ACK on last chunk
            let _ = send_tcp_segment(
                self.client_ip,
                port,
                self.client_port,
                self.srv_seq,
                self.srv_ack,
                flags,
                chunk,
            );
            self.srv_seq = self.srv_seq.wrapping_add(chunk.len() as u32);
            off = end;
        }
    }

    fn send_packet(&mut self, port: u16, rng: &mut FastRng, payload: &[u8]) {
        let block_size = if self.s2c_cipher.is_some() { 16 } else { 8 };
        let base = 4 + 1 + payload.len();
        let mut pad_len = block_size - (base % block_size);
        if pad_len < 4 {
            pad_len += block_size;
        }
        let pkt_len = (1 + payload.len() + pad_len) as u32;
        let mut pkt = Vec::with_capacity(4 + pkt_len as usize + 32);
        pkt.extend_from_slice(&pkt_len.to_be_bytes());
        pkt.push(pad_len as u8);
        pkt.extend_from_slice(payload);
        let pad_start = pkt.len();
        pkt.resize(pad_start + pad_len, 0);
        rng.fill_bytes(&mut pkt[pad_start..pad_start + pad_len]);

        let mac_opt = if let Some(mac_key) = self.s2c_mac {
            let mut h = HmacSha256::new_from_slice(&mac_key).unwrap();
            h.update(&self.seq_s2c.to_be_bytes());
            h.update(&pkt);
            let tag = h.finalize().into_bytes();
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&tag);
            Some(arr)
        } else {
            None
        };

        if let Some(cipher) = self.s2c_cipher.as_mut() {
            cipher.apply_keystream(&mut pkt);
        }
        if let Some(mac) = mac_opt {
            pkt.extend_from_slice(&mac);
        }

        self.seq_s2c = self.seq_s2c.wrapping_add(1);
        self.send_raw(port, &pkt);
    }

    fn send_kexinit(&mut self, port: u16, rng: &mut FastRng) {
        let mut payload = Vec::with_capacity(256);
        payload.push(SSH_MSG_KEXINIT);
        let mut cookie = [0u8; 16];
        rng.fill_bytes(&mut cookie);
        payload.extend_from_slice(&cookie);
        put_str(&mut payload, b"ecdh-sha2-nistp256");
        put_str(&mut payload, b"ecdsa-sha2-nistp256");
        put_str(&mut payload, b"aes128-ctr");
        put_str(&mut payload, b"aes128-ctr");
        put_str(&mut payload, b"hmac-sha2-256");
        put_str(&mut payload, b"hmac-sha2-256");
        put_str(&mut payload, b"none");
        put_str(&mut payload, b"none");
        put_str(&mut payload, b"");
        put_str(&mut payload, b"");
        payload.push(0); // first_kex_packet_follows = false
        put_u32(&mut payload, 0); // reserved
        self.i_s = payload.clone();
        self.send_packet(port, rng, &payload);
    }

    fn send_channel_data(&mut self, port: u16, rng: &mut FastRng, text: &[u8]) {
        if !self.chan_open || text.is_empty() {
            return;
        }
        // Chunk large outputs so each SSH packet stays well below 16 KiB
        let mut off = 0;
        while off < text.len() {
            let end = (off + 8192).min(text.len());
            let mut p = Vec::with_capacity(9 + (end - off));
            p.push(SSH_MSG_CHANNEL_DATA);
            put_u32(&mut p, self.client_chan);
            put_str(&mut p, &text[off..end]);
            self.send_packet(port, rng, &p);
            off = end;
        }
    }

    fn send_channel_crlf(&mut self, port: u16, rng: &mut FastRng, text: &str) {
        if self.pty_active {
            let mut out = Vec::with_capacity(text.len() + 64);
            for b in text.bytes() {
                if b == b'\n' {
                    out.push(b'\r');
                }
                out.push(b);
            }
            self.send_channel_data(port, rng, &out);
        } else {
            self.send_channel_data(port, rng, text.as_bytes());
        }
    }

    fn send_channel_exit_and_close(&mut self, port: u16, rng: &mut FastRng, code: u32) {
        if !self.chan_open {
            return;
        }
        let mut req = Vec::with_capacity(32);
        req.push(SSH_MSG_CHANNEL_REQUEST);
        put_u32(&mut req, self.client_chan);
        put_str(&mut req, b"exit-status");
        req.push(0); // want_reply = false
        put_u32(&mut req, code);
        self.send_packet(port, rng, &req);

        let mut eof = Vec::with_capacity(5);
        eof.push(SSH_MSG_CHANNEL_EOF);
        put_u32(&mut eof, self.client_chan);
        self.send_packet(port, rng, &eof);

        let mut cls = Vec::with_capacity(5);
        cls.push(SSH_MSG_CHANNEL_CLOSE);
        put_u32(&mut cls, self.client_chan);
        self.send_packet(port, rng, &cls);
        self.chan_open = false;
        self.shell_active = false;
    }

    /// Try to extract one complete SSH binary packet payload from `self.rx_buf`.
    fn next_packet(&mut self) -> Result<Option<Vec<u8>>, &'static str> {
        let encrypted = self.c2s_cipher.is_some();
        let mac_len = if self.c2s_mac.is_some() { 32 } else { 0 };

        let hdr = if let Some(h) = self.decrypted_hdr {
            h
        } else {
            if self.rx_buf.len() < 4 {
                return Ok(None);
            }
            let mut h = [self.rx_buf[0], self.rx_buf[1], self.rx_buf[2], self.rx_buf[3]];
            if let Some(cipher) = self.c2s_cipher.as_mut() {
                cipher.apply_keystream(&mut h);
            }
            self.decrypted_hdr = Some(h);
            h
        };

        let pkt_len = u32::from_be_bytes(hdr) as usize;
        if pkt_len < 2 || pkt_len > 65536 {
            return Err("invalid SSH packet length");
        }
        let total = 4 + pkt_len + mac_len;
        if self.rx_buf.len() < total {
            return Ok(None);
        }

        // We have the full packet!
        self.decrypted_hdr = None;
        let mut body = self.rx_buf[4..4 + pkt_len].to_vec();
        if encrypted {
            if let Some(cipher) = self.c2s_cipher.as_mut() {
                cipher.apply_keystream(&mut body);
            }
        }

        if let Some(mac_key) = self.c2s_mac {
            let rx_mac = &self.rx_buf[4 + pkt_len..total];
            let mut h = HmacSha256::new_from_slice(&mac_key).unwrap();
            h.update(&self.seq_c2s.to_be_bytes());
            h.update(&hdr);
            h.update(&body);
            if h.verify_slice(rx_mac).is_err() {
                return Err("SSH HMAC verification failed");
            }
        }

        self.rx_buf.drain(..total);
        self.seq_c2s = self.seq_c2s.wrapping_add(1);

        let pad_len = body[0] as usize;
        if 1 + pad_len > body.len() {
            return Err("invalid SSH padding length");
        }
        let payload = body[1..body.len() - pad_len].to_vec();
        Ok(Some(payload))
    }
}

pub struct SshdServer {
    port: u16,
    rng: FastRng,
    host_sk: SecretKey,
    host_pub_blob: Vec<u8>,
    conn: Option<SshConn>,
    sessions_served: usize,
    next_isn: u32,
}

impl SshdServer {
    pub fn new(port: u16) -> Self {
        let mut rng = FastRng::new(0x5353_4832_4152_4E53);
        let host_sk = rng.gen_p256_secret();
        let host_pk = host_sk.public_key();
        let pt = host_pk.to_encoded_point(false);

        let mut host_pub_blob = Vec::with_capacity(128);
        put_str(&mut host_pub_blob, b"ecdsa-sha2-nistp256");
        put_str(&mut host_pub_blob, b"nistp256");
        put_str(&mut host_pub_blob, pt.as_bytes());

        Self {
            port,
            rng,
            host_sk,
            host_pub_blob,
            conn: None,
            sessions_served: 0,
            next_isn: 0x3A55_1000,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn sessions_served(&self) -> usize {
        self.sessions_served
    }

    fn process_ssh_stream(&mut self, verbose: bool) {
        let port = self.port;
        let mut close_conn = false;

        loop {
            let Some(conn) = self.conn.as_mut() else {
                break;
            };

            if conn.stage == SshStage::Banner {
                if let Some(nl) = conn.rx_buf.iter().position(|&b| b == b'\n') {
                    let line = conn.rx_buf.drain(..=nl).collect::<Vec<u8>>();
                    let mut end = line.len();
                    while end > 0 && (line[end - 1] == b'\n' || line[end - 1] == b'\r') {
                        end -= 1;
                    }
                    let banner = &line[..end];
                    if banner.starts_with(b"SSH-2.0-") {
                        conn.v_c = banner.to_vec();
                        if verbose {
                            let s = core::str::from_utf8(banner).unwrap_or("SSH-2.0");
                            vga_buffer::set_color(Color::LightCyan, Color::Black);
                            println!("  [SSH] Client banner: {}", s);
                            vga_buffer::clear_color();
                        }
                        conn.stage = SshStage::KexInit;
                        conn.send_kexinit(port, &mut self.rng);
                        continue;
                    }
                    // Skip any pre-banner lines per RFC 4253 §4.2
                    continue;
                }
                break;
            }

            let pkt = match conn.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => break,
                Err(e) => {
                    if verbose {
                        println!("  [SSH] Protocol error: {}", e);
                    }
                    close_conn = true;
                    break;
                }
            };

            if pkt.is_empty() {
                continue;
            }
            let msg_type = pkt[0];
            match msg_type {
                SSH_MSG_DISCONNECT => {
                    if verbose {
                        println!("  [SSH] Client disconnected.");
                    }
                    close_conn = true;
                    break;
                }
                SSH_MSG_IGNORE | SSH_MSG_DEBUG | SSH_MSG_UNIMPLEMENTED => {}
                SSH_MSG_KEXINIT => {
                    conn.i_c = pkt;
                    conn.stage = SshStage::KexEcdh;
                }
                SSH_MSG_KEX_ECDH_INIT => {
                    let mut r = Reader::new(&pkt[1..]);
                    let Some(q_c_bytes) = r.read_bytes() else {
                        close_conn = true;
                        break;
                    };
                    let Ok(q_c_pk) = PublicKey::from_sec1_bytes(q_c_bytes) else {
                        if verbose {
                            println!("  [SSH] Invalid client P-256 point.");
                        }
                        close_conn = true;
                        break;
                    };

                    // Ephemeral server P-256 keypair
                    let eph_sk = self.rng.gen_p256_secret();
                    let eph_pk = eph_sk.public_key();
                    let q_s_pt = eph_pk.to_encoded_point(false);
                    let q_s_bytes = q_s_pt.as_bytes();

                    let shared = diffie_hellman(eph_sk.to_nonzero_scalar(), q_c_pk.as_affine());
                    let mut k_mpint = Vec::with_capacity(40);
                    put_mpint(&mut k_mpint, shared.raw_secret_bytes().as_slice());

                    // Exchange hash H = SHA-256(V_C || V_S || I_C || I_S || K_S || Q_C || Q_S || K)
                    let mut h_in = Vec::with_capacity(1024);
                    put_str(&mut h_in, &conn.v_c);
                    put_str(&mut h_in, SERVER_BANNER);
                    put_str(&mut h_in, &conn.i_c);
                    put_str(&mut h_in, &conn.i_s);
                    put_str(&mut h_in, &self.host_pub_blob);
                    put_str(&mut h_in, q_c_bytes);
                    put_str(&mut h_in, q_s_bytes);
                    h_in.extend_from_slice(&k_mpint);

                    let h_digest = Sha256::digest(&h_in);
                    let mut h_arr = [0u8; 32];
                    h_arr.copy_from_slice(&h_digest);

                    let sid = *conn.session_id.get_or_insert(h_arr);

                    // Sign H with ECDSA P-256 host key (RFC 5656 §3.1.2)
                    let signing_key = SigningKey::from(&self.host_sk);
                    let sig: Signature = signing_key.sign(&h_arr);
                    let (r_s, s_s) = sig.split_bytes();
                    let mut sig_inner = Vec::with_capacity(80);
                    put_mpint(&mut sig_inner, r_s.as_slice());
                    put_mpint(&mut sig_inner, s_s.as_slice());
                    let mut sig_blob = Vec::with_capacity(120);
                    put_str(&mut sig_blob, b"ecdsa-sha2-nistp256");
                    put_str(&mut sig_blob, &sig_inner);

                    // Send SSH_MSG_KEX_ECDH_REPLY (31)
                    let mut reply = Vec::with_capacity(300);
                    reply.push(SSH_MSG_KEX_ECDH_REPLY);
                    put_str(&mut reply, &self.host_pub_blob);
                    put_str(&mut reply, q_s_bytes);
                    put_str(&mut reply, &sig_blob);
                    conn.send_packet(port, &mut self.rng, &reply);

                    // Derive keys (RFC 4253 §7.2)
                    let iv_c2s_v = derive_key(&k_mpint, &h_arr, b'A', &sid, 16);
                    let iv_s2c_v = derive_key(&k_mpint, &h_arr, b'B', &sid, 16);
                    let enc_c2s_v = derive_key(&k_mpint, &h_arr, b'C', &sid, 16);
                    let enc_s2c_v = derive_key(&k_mpint, &h_arr, b'D', &sid, 16);
                    let mac_c2s_v = derive_key(&k_mpint, &h_arr, b'E', &sid, 32);
                    let mac_s2c_v = derive_key(&k_mpint, &h_arr, b'F', &sid, 32);

                    let mut pk = PendingKeys {
                        iv_c2s: [0; 16],
                        iv_s2c: [0; 16],
                        enc_c2s: [0; 16],
                        enc_s2c: [0; 16],
                        mac_c2s: [0; 32],
                        mac_s2c: [0; 32],
                    };
                    pk.iv_c2s.copy_from_slice(&iv_c2s_v);
                    pk.iv_s2c.copy_from_slice(&iv_s2c_v);
                    pk.enc_c2s.copy_from_slice(&enc_c2s_v);
                    pk.enc_s2c.copy_from_slice(&enc_s2c_v);
                    pk.mac_c2s.copy_from_slice(&mac_c2s_v);
                    pk.mac_s2c.copy_from_slice(&mac_s2c_v);

                    // Send SSH_MSG_NEWKEYS (21) and immediately activate s2c crypto
                    conn.send_packet(port, &mut self.rng, &[SSH_MSG_NEWKEYS]);
                    conn.s2c_cipher = Some(Aes128Ctr::new(&pk.enc_s2c.into(), &pk.iv_s2c.into()));
                    conn.s2c_mac = Some(pk.mac_s2c);
                    conn.pending_keys = Some(pk);
                    conn.stage = SshStage::NewKeys;
                }
                SSH_MSG_NEWKEYS => {
                    if let Some(pk) = conn.pending_keys.take() {
                        conn.c2s_cipher = Some(Aes128Ctr::new(&pk.enc_c2s.into(), &pk.iv_c2s.into()));
                        conn.c2s_mac = Some(pk.mac_c2s);
                        conn.stage = SshStage::Active;
                        if verbose {
                            vga_buffer::set_color(Color::LightGreen, Color::Black);
                            println!("  [SSH] Encrypted tunnel established (ECDH-P256 + AES128-CTR + HMAC-SHA256)");
                            vga_buffer::clear_color();
                        }
                    }
                }
                SSH_MSG_SERVICE_REQUEST => {
                    let mut r = Reader::new(&pkt[1..]);
                    let svc = r.read_str().unwrap_or("");
                    if svc == "ssh-userauth" {
                        let mut acc = Vec::with_capacity(32);
                        acc.push(SSH_MSG_SERVICE_ACCEPT);
                        put_str(&mut acc, b"ssh-userauth");
                        conn.send_packet(port, &mut self.rng, &acc);
                    }
                }
                SSH_MSG_USERAUTH_REQUEST => {
                    let mut r = Reader::new(&pkt[1..]);
                    let user = r.read_str().unwrap_or("arns").to_string();
                    let _svc = r.read_str().unwrap_or("");
                    let method = r.read_str().unwrap_or("");
                    if method == "none" || method == "password" {
                        conn.authed = true;
                        conn.username = user.clone();
                        self.sessions_served += 1;
                        if verbose {
                            vga_buffer::set_color(Color::LightGreen, Color::Black);
                            println!("  [SSH] Authenticated user '{}' ({})", user, method);
                            vga_buffer::clear_color();
                        }
                        conn.send_packet(port, &mut self.rng, &[SSH_MSG_USERAUTH_SUCCESS]);
                    } else {
                        let mut fail = Vec::with_capacity(32);
                        fail.push(SSH_MSG_USERAUTH_FAILURE);
                        put_str(&mut fail, b"none,password");
                        fail.push(0); // partial_success = false
                        conn.send_packet(port, &mut self.rng, &fail);
                    }
                }
                SSH_MSG_GLOBAL_REQUEST => {
                    let mut r = Reader::new(&pkt[1..]);
                    let _req = r.read_str();
                    if r.read_bool().unwrap_or(false) {
                        conn.send_packet(port, &mut self.rng, &[SSH_MSG_REQUEST_FAILURE]);
                    }
                }
                SSH_MSG_CHANNEL_OPEN => {
                    let mut r = Reader::new(&pkt[1..]);
                    let ctype = r.read_str().unwrap_or("");
                    let sender_chan = r.read_u32().unwrap_or(0);
                    if ctype == "session" {
                        conn.chan_open = true;
                        conn.client_chan = sender_chan;
                        let mut conf = Vec::with_capacity(24);
                        conf.push(SSH_MSG_CHANNEL_OPEN_CONFIRMATION);
                        put_u32(&mut conf, sender_chan);
                        put_u32(&mut conf, 0); // server channel 0
                        put_u32(&mut conf, 65536); // initial window
                        put_u32(&mut conf, 16384); // max packet
                        conn.send_packet(port, &mut self.rng, &conf);
                    }
                }
                SSH_MSG_CHANNEL_WINDOW_ADJUST => {}
                SSH_MSG_CHANNEL_REQUEST => {
                    let mut r = Reader::new(&pkt[1..]);
                    let _rec_chan = r.read_u32();
                    let req_type = r.read_str().unwrap_or("");
                    let want_reply = r.read_bool().unwrap_or(false);
                    match req_type {
                        "pty-req" => {
                            conn.pty_active = true;
                            if want_reply {
                                let mut ok = Vec::with_capacity(5);
                                ok.push(SSH_MSG_CHANNEL_SUCCESS);
                                put_u32(&mut ok, conn.client_chan);
                                conn.send_packet(port, &mut self.rng, &ok);
                            }
                        }
                        "env" | "window-change" | "signal" => {
                            if want_reply {
                                let mut ok = Vec::with_capacity(5);
                                ok.push(SSH_MSG_CHANNEL_SUCCESS);
                                put_u32(&mut ok, conn.client_chan);
                                conn.send_packet(port, &mut self.rng, &ok);
                            }
                        }
                        "shell" => {
                            conn.shell_active = true;
                            if want_reply {
                                let mut ok = Vec::with_capacity(5);
                                ok.push(SSH_MSG_CHANNEL_SUCCESS);
                                put_u32(&mut ok, conn.client_chan);
                                conn.send_packet(port, &mut self.rng, &ok);
                            }
                            let welcome = format!(
                                "\x1b[36m=== ArnsOS v{} SSH-2 Shell (user: {}) ===\x1b[0m\nType 'help' for commands, 'exit' to disconnect.\n\x1b[32m{}\x1b[0m",
                                env!("CARGO_PKG_VERSION"),
                                conn.username,
                                shell::remote_prompt()
                            );
                            conn.send_channel_crlf(port, &mut self.rng, &welcome);
                        }
                        "exec" => {
                            let cmd = r.read_str().unwrap_or("").to_string();
                            if want_reply {
                                let mut ok = Vec::with_capacity(5);
                                ok.push(SSH_MSG_CHANNEL_SUCCESS);
                                put_u32(&mut ok, conn.client_chan);
                                conn.send_packet(port, &mut self.rng, &ok);
                            }
                            if verbose {
                                println!("  [SSH] exec: {}", cmd);
                            }
                            let out = shell::exec_remote(&cmd);
                            conn.send_channel_crlf(port, &mut self.rng, &out);
                            conn.send_channel_exit_and_close(port, &mut self.rng, 0);
                        }
                        _ => {
                            if want_reply {
                                let mut fail = Vec::with_capacity(5);
                                fail.push(SSH_MSG_CHANNEL_FAILURE);
                                put_u32(&mut fail, conn.client_chan);
                                conn.send_packet(port, &mut self.rng, &fail);
                            }
                        }
                    }
                }
                SSH_MSG_CHANNEL_DATA => {
                    let mut r = Reader::new(&pkt[1..]);
                    let _rec_chan = r.read_u32();
                    let data = r.read_bytes().unwrap_or(&[]).to_vec();
                    if conn.shell_active {
                        for &b in &data {
                            match b {
                                b'\r' | b'\n' => {
                                    conn.send_channel_data(port, &mut self.rng, b"\r\n");
                                    let line = core::mem::take(&mut conn.line_buf);
                                    let trimmed = line.trim();
                                    if matches!(trimmed, "exit" | "quit" | "logout") {
                                        conn.send_channel_crlf(port, &mut self.rng, "Bye!\n");
                                        conn.send_channel_exit_and_close(port, &mut self.rng, 0);
                                        break;
                                    }
                                    if !trimmed.is_empty() {
                                        if verbose {
                                            println!("  [SSH] > {}", trimmed);
                                        }
                                        let out = shell::exec_remote(trimmed);
                                        conn.send_channel_crlf(port, &mut self.rng, &out);
                                    }
                                    let prompt = format!("\x1b[32m{}\x1b[0m", shell::remote_prompt());
                                    conn.send_channel_data(port, &mut self.rng, prompt.as_bytes());
                                }
                                0x7F | 0x08 => {
                                    if conn.line_buf.pop().is_some() {
                                        conn.send_channel_data(port, &mut self.rng, b"\x08 \x08");
                                    }
                                }
                                0x03 => {
                                    conn.line_buf.clear();
                                    let prompt = format!("^C\r\n\x1b[32m{}\x1b[0m", shell::remote_prompt());
                                    conn.send_channel_data(port, &mut self.rng, prompt.as_bytes());
                                }
                                0x04 => {
                                    if conn.line_buf.is_empty() {
                                        conn.send_channel_crlf(port, &mut self.rng, "\nBye!\n");
                                        conn.send_channel_exit_and_close(port, &mut self.rng, 0);
                                        break;
                                    }
                                }
                                0x20..=0x7E => {
                                    if conn.line_buf.len() < 200 {
                                        conn.line_buf.push(b as char);
                                        conn.send_channel_data(port, &mut self.rng, &[b]);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                SSH_MSG_CHANNEL_EOF | SSH_MSG_CHANNEL_CLOSE => {
                    if conn.chan_open {
                        let mut cls = Vec::with_capacity(5);
                        cls.push(SSH_MSG_CHANNEL_CLOSE);
                        put_u32(&mut cls, conn.client_chan);
                        conn.send_packet(port, &mut self.rng, &cls);
                        conn.chan_open = false;
                        conn.shell_active = false;
                    }
                }
                _ => {}
            }
        }

        if close_conn {
            if let Some(c) = self.conn.take() {
                let _ = send_tcp_segment(
                    c.client_ip,
                    port,
                    c.client_port,
                    c.srv_seq,
                    c.srv_ack,
                    0x11, // FIN+ACK
                    &[],
                );
            }
        }
    }

    /// Non-blocking packet poll (used by both foreground `sshd` and background `service start sshd`).
    pub fn poll_packets(&mut self, max_packets: usize, verbose: bool) {
        if !nic_is_present() {
            return;
        }
        let mut frame = [0u8; 2048];
        for _ in 0..max_packets {
            let Some(len) = nic_recv(&mut frame) else {
                break;
            };
            if len < 14 {
                continue;
            }
            let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
            if ethertype == ETHERTYPE_ARP {
                handle_arp(&frame[14..len]);
                continue;
            }
            if ethertype != ETHERTYPE_IPV4 || len < 34 {
                continue;
            }
            let ip = &frame[14..len];
            let ihl = ((ip[0] & 0x0F) as usize) * 4;
            if ihl < 20 || ip.len() < ihl + 20 || ip[9] != 6 {
                continue;
            }
            let total_len = (u16::from_be_bytes([ip[2], ip[3]]) as usize).min(ip.len());
            if total_len < ihl + 20 {
                continue;
            }
            let client_ip = [ip[12], ip[13], ip[14], ip[15]];
            let tcp = &ip[ihl..total_len];
            let client_port = u16::from_be_bytes([tcp[0], tcp[1]]);
            let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
            if dst_port != self.port {
                continue;
            }
            let seg_seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
            let data_off = ((tcp[12] >> 4) as usize) * 4;
            if data_off < 20 || tcp.len() < data_off {
                continue;
            }
            let flags = tcp[13];
            let payload = &tcp[data_off..];

            if (flags & 0x04) != 0 {
                // RST
                if let Some(c) = self.conn.as_ref() {
                    if c.client_ip == client_ip && c.client_port == client_port {
                        self.conn = None;
                    }
                }
                continue;
            }

            if (flags & 0x02) != 0 && (flags & 0x10) == 0 {
                // SYN -> start new SSH connection
                let isn = self.next_isn;
                self.next_isn = self.next_isn.wrapping_add(0x10000);
                let ack = seg_seq.wrapping_add(1);
                let _ = send_tcp_segment(client_ip, self.port, client_port, isn, ack, 0x12, &[]);
                let conn = SshConn::new(client_ip, client_port, isn.wrapping_add(1), ack);
                self.conn = Some(conn);
                if verbose {
                    vga_buffer::set_color(Color::Yellow, Color::Black);
                    println!(
                        "  [SSH] Connection from {}.{}.{}.{}:{}",
                        client_ip[0], client_ip[1], client_ip[2], client_ip[3], client_port
                    );
                    vga_buffer::clear_color();
                }
                continue;
            }

            if (flags & 0x10) != 0 {
                if let Some(c) = self.conn.as_mut() {
                    if c.client_ip == client_ip && c.client_port == client_port && !c.banner_sent {
                        c.banner_sent = true;
                        let mut banner = Vec::with_capacity(SERVER_BANNER.len() + 2);
                        banner.extend_from_slice(SERVER_BANNER);
                        banner.extend_from_slice(b"\r\n");
                        c.send_raw(self.port, &banner);
                    }
                }
            }

            if !payload.is_empty() {
                if let Some(c) = self.conn.as_mut() {
                    if c.client_ip == client_ip && c.client_port == client_port {
                        let diff = c.srv_ack.wrapping_sub(seg_seq) as i32;
                        if diff >= 0 && (diff as usize) < payload.len() {
                            let new_data = &payload[diff as usize..];
                            c.rx_buf.extend_from_slice(new_data);
                            c.srv_ack = c.srv_ack.wrapping_add(new_data.len() as u32);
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
                    }
                }
                self.process_ssh_stream(verbose);
            }

            if (flags & 0x01) != 0 {
                if let Some(c) = self.conn.take() {
                    if c.client_ip == client_ip && c.client_port == client_port {
                        let _ = send_tcp_segment(
                            client_ip,
                            self.port,
                            client_port,
                            c.srv_seq,
                            c.srv_ack.wrapping_add(1),
                            0x11,
                            &[],
                        );
                    } else {
                        self.conn = Some(c);
                    }
                }
            }
        }
    }
}

/// Run the interactive ArnsOS SSH-2 Server on `port` (default 22) until Esc/Q is pressed.
pub fn run(port: u16) {
    if !nic_is_present() {
        println!("No Ethernet NIC detected.");
        return;
    }
    let (_, _, _, ip, _, _) = summary();
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!(
        "=== ArnsSSHD Server Listening on {}.{}.{}.{}:{} ===",
        ip[0], ip[1], ip[2], ip[3], port
    );
    vga_buffer::set_color(Color::Yellow, Color::Black);
    println!("  -> Crypto: ecdh-sha2-nistp256 | ecdsa-sha2-nistp256 | aes128-ctr | hmac-sha2-256");
    println!("  -> QEMU  : ssh -p 2222 arns@localhost  (no password needed)");
    println!("  -> Tip   : use 'service start sshd' to run it in the background!");
    println!("  -> Press Esc or Q to stop.\n");
    vga_buffer::clear_color();

    let mut kb = Keyboard::new(
        ScancodeSet1::new(),
        layouts::Us104Key,
        HandleControl::Ignore,
    );
    let mut server = SshdServer::new(port);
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
                        println!(
                            "ArnsSSHD stopped ({} session(s) served).",
                            server.sessions_served()
                        );
                        return;
                    }
                }
            }
        }
        server.poll_packets(32, true);
        core::hint::spin_loop();
    }
}
