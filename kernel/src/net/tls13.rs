//! **ArnsTLS 1.3** — Pure-Rust `#![no_std]` RFC 8446 TLS 1.3 Client
//!
//! Supports:
//! - Key Exchange: **X25519** (`0x001D`)
//! - Cipher Suites:
//!   * `TLS_AES_128_GCM_SHA256` (`0x1301`)
//!   * `TLS_AES_256_GCM_SHA384` (`0x1302`)
//!   * `TLS_CHACHA20_POLY1305_SHA256` (`0x1303`)
//! - Handles arbitrarily large / fragmented TLS 1.3 certificate chains & NewSessionTickets
//! - Implements `embedded_io::Read` and `embedded_io::Write` as a drop-in stream wrapper.

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use aes_gcm::{Aes128Gcm, Aes256Gcm, KeyInit, aead::AeadInPlace};
use chacha20poly1305::ChaCha20Poly1305;
use embedded_io::{ErrorType, Read as IoRead, Write as IoWrite};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha384};
use x25519_dalek::{PublicKey, StaticSecret};

const CT_CHANGE_CIPHER_SPEC: u8 = 20;
const CT_ALERT: u8 = 21;
const CT_HANDSHAKE: u8 = 22;
const CT_APP_DATA: u8 = 23;

const HS_CLIENT_HELLO: u8 = 1;
const HS_SERVER_HELLO: u8 = 2;
const HS_NEW_SESSION_TICKET: u8 = 4;
const HS_FINISHED: u8 = 20;

const CS_AES_128_GCM_SHA256: u16 = 0x1301;
const CS_AES_256_GCM_SHA384: u16 = 0x1302;
const CS_CHACHA20_POLY1305_SHA256: u16 = 0x1303;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CipherSuite {
    Aes128GcmSha256,
    Aes256GcmSha384,
    ChaCha20Poly1305Sha256,
}

impl CipherSuite {
    fn from_u16(v: u16) -> Option<Self> {
        match v {
            CS_AES_128_GCM_SHA256 => Some(Self::Aes128GcmSha256),
            CS_AES_256_GCM_SHA384 => Some(Self::Aes256GcmSha384),
            CS_CHACHA20_POLY1305_SHA256 => Some(Self::ChaCha20Poly1305Sha256),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Aes128GcmSha256 => "TLS_AES_128_GCM_SHA256",
            Self::Aes256GcmSha384 => "TLS_AES_256_GCM_SHA384",
            Self::ChaCha20Poly1305Sha256 => "TLS_CHACHA20_POLY1305_SHA256",
        }
    }

    fn key_len(self) -> usize {
        match self {
            Self::Aes128GcmSha256 => 16,
            Self::Aes256GcmSha384 | Self::ChaCha20Poly1305Sha256 => 32,
        }
    }

    fn hash_len(self) -> usize {
        match self {
            Self::Aes256GcmSha384 => 48,
            _ => 32,
        }
    }

    fn is_sha384(self) -> bool {
        self == Self::Aes256GcmSha384
    }
}

struct TrafficKeys {
    suite: CipherSuite,
    key: [u8; 32],
    iv: [u8; 12],
    seq: u64,
}

impl TrafficKeys {
    fn from_secret(suite: CipherSuite, secret: &[u8]) -> Self {
        let mut key = [0u8; 32];
        let mut iv = [0u8; 12];
        hkdf_expand_label(suite, secret, b"key", &[], &mut key[..suite.key_len()]);
        hkdf_expand_label(suite, secret, b"iv", &[], &mut iv);
        Self { suite, key, iv, seq: 0 }
    }

    fn nonce(&self) -> [u8; 12] {
        let mut n = self.iv;
        let sb = self.seq.to_be_bytes();
        for i in 0..8 {
            n[4 + i] ^= sb[i];
        }
        n
    }

    fn encrypt_record(&mut self, inner_ct: u8, plaintext: &[u8]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(plaintext.len() + 1 + 16);
        buf.extend_from_slice(plaintext);
        buf.push(inner_ct);
        let ct_len = (buf.len() + 16) as u16;
        let aad = [CT_APP_DATA, 0x03, 0x03, (ct_len >> 8) as u8, (ct_len & 0xFF) as u8];
        let nonce = self.nonce();
        self.seq += 1;

        let tag_ok = match self.suite {
            CipherSuite::Aes128GcmSha256 => {
                let cipher = Aes128Gcm::new_from_slice(&self.key[..16]).unwrap();
                cipher.encrypt_in_place(&nonce.into(), &aad, &mut buf).is_ok()
            }
            CipherSuite::Aes256GcmSha384 => {
                let cipher = Aes256Gcm::new_from_slice(&self.key[..32]).unwrap();
                cipher.encrypt_in_place(&nonce.into(), &aad, &mut buf).is_ok()
            }
            CipherSuite::ChaCha20Poly1305Sha256 => {
                let cipher = ChaCha20Poly1305::new_from_slice(&self.key[..32]).unwrap();
                cipher.encrypt_in_place(&nonce.into(), &aad, &mut buf).is_ok()
            }
        };
        if !tag_ok {
            return Vec::new();
        }
        let mut rec = Vec::with_capacity(5 + buf.len());
        rec.extend_from_slice(&aad);
        rec.extend_from_slice(&buf);
        rec
    }

    fn decrypt_record(&mut self, hdr5: &[u8; 5], ciphertext: &[u8]) -> Result<(u8, Vec<u8>), &'static str> {
        if ciphertext.len() < 17 {
            return Err("TLS record too short");
        }
        let mut buf = ciphertext.to_vec();
        let nonce = self.nonce();
        self.seq += 1;

        let ok = match self.suite {
            CipherSuite::Aes128GcmSha256 => {
                let cipher = Aes128Gcm::new_from_slice(&self.key[..16]).unwrap();
                cipher.decrypt_in_place(&nonce.into(), hdr5, &mut buf).is_ok()
            }
            CipherSuite::Aes256GcmSha384 => {
                let cipher = Aes256Gcm::new_from_slice(&self.key[..32]).unwrap();
                cipher.decrypt_in_place(&nonce.into(), hdr5, &mut buf).is_ok()
            }
            CipherSuite::ChaCha20Poly1305Sha256 => {
                let cipher = ChaCha20Poly1305::new_from_slice(&self.key[..32]).unwrap();
                cipher.decrypt_in_place(&nonce.into(), hdr5, &mut buf).is_ok()
            }
        };
        if !ok {
            return Err("TLS AEAD decrypt failed");
        }
        // Strip zero padding and extract inner content type
        while buf.last() == Some(&0) {
            buf.pop();
        }
        let ct = buf.pop().ok_or("Empty TLS inner plaintext")?;
        Ok((ct, buf))
    }
}

fn transcript_hash(suite: CipherSuite, transcript: &[u8]) -> Vec<u8> {
    if suite.is_sha384() {
        Sha384::digest(transcript).to_vec()
    } else {
        Sha256::digest(transcript).to_vec()
    }
}

fn hkdf_extract(suite: CipherSuite, salt: &[u8], ikm: &[u8]) -> Vec<u8> {
    if suite.is_sha384() {
        let (prk, _) = Hkdf::<Sha384>::extract(Some(salt), ikm);
        prk.to_vec()
    } else {
        let (prk, _) = Hkdf::<Sha256>::extract(Some(salt), ikm);
        prk.to_vec()
    }
}

fn hkdf_expand_label(suite: CipherSuite, secret: &[u8], label: &[u8], context: &[u8], out: &mut [u8]) {
    let full_label_len = 6 + label.len();
    let mut info = Vec::with_capacity(2 + 1 + full_label_len + 1 + context.len());
    let out_len = out.len() as u16;
    info.extend_from_slice(&out_len.to_be_bytes());
    info.push(full_label_len as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(context.len() as u8);
    info.extend_from_slice(context);

    if suite.is_sha384() {
        let hk = Hkdf::<Sha384>::from_prk(secret).unwrap();
        let _ = hk.expand(&info, out);
    } else {
        let hk = Hkdf::<Sha256>::from_prk(secret).unwrap();
        let _ = hk.expand(&info, out);
    }
}

fn derive_secret(suite: CipherSuite, secret: &[u8], label: &[u8], transcript: &[u8]) -> Vec<u8> {
    let th = transcript_hash(suite, transcript);
    let mut out = vec![0u8; suite.hash_len()];
    hkdf_expand_label(suite, secret, label, &th, &mut out);
    out
}

fn hmac_sign(suite: CipherSuite, key: &[u8], data: &[u8]) -> Vec<u8> {
    if suite.is_sha384() {
        let mut mac = <Hmac<Sha384> as Mac>::new_from_slice(key).unwrap();
        mac.update(data);
        mac.finalize().into_bytes().to_vec()
    } else {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).unwrap();
        mac.update(data);
        mac.finalize().into_bytes().to_vec()
    }
}

fn fill_random(out: &mut [u8]) {
    let mut s = unsafe { core::arch::x86_64::_rdtsc() }
        ^ (crate::interrupts::ticks().wrapping_mul(0x9E37_79B9_7F4A_7C15));
    if s == 0 {
        s = 0xA5A5_1234_DEAD_BEEF;
    }
    for b in out.iter_mut() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        *b = (s >> 24) as u8;
    }
}

fn read_exact_io<S: IoRead>(s: &mut S, buf: &mut [u8]) -> Result<(), &'static str> {
    let mut off = 0;
    while off < buf.len() {
        match s.read(&mut buf[off..]) {
            Ok(0) => return Err("Unexpected EOF during TLS"),
            Ok(n) => off += n,
            Err(_) => return Err("TCP read error during TLS"),
        }
    }
    Ok(())
}

fn write_all_io<S: IoWrite>(s: &mut S, data: &[u8]) -> Result<(), &'static str> {
    let mut off = 0;
    while off < data.len() {
        match s.write(&data[off..]) {
            Ok(0) => return Err("TCP write 0 bytes during TLS"),
            Ok(n) => off += n,
            Err(_) => return Err("TCP write error during TLS"),
        }
    }
    Ok(())
}

fn read_raw_record<S: IoRead>(s: &mut S) -> Result<(u8, [u8; 5], Vec<u8>), &'static str> {
    let mut hdr = [0u8; 5];
    read_exact_io(s, &mut hdr)?;
    let ct = hdr[0];
    let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
    if len > 18432 {
        return Err("TLS record exceeds max length");
    }
    let mut body = vec![0u8; len];
    read_exact_io(s, &mut body)?;
    Ok((ct, hdr, body))
}

fn build_client_hello(host: &str, client_random: &[u8; 32], x25519_pub: &[u8; 32]) -> Vec<u8> {
    let mut exts = Vec::with_capacity(256);

    // 1. SNI (0x0000)
    if !host.is_empty() && !host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        let h = host.as_bytes();
        let entry_len = (h.len() + 3) as u16;
        let list_len = entry_len;
        let ext_len = list_len + 2;
        exts.extend_from_slice(&0x0000u16.to_be_bytes());
        exts.extend_from_slice(&ext_len.to_be_bytes());
        exts.extend_from_slice(&list_len.to_be_bytes());
        exts.push(0x00); // host_name
        exts.extend_from_slice(&(h.len() as u16).to_be_bytes());
        exts.extend_from_slice(h);
    }

    // 2. supported_versions (0x002B): TLS 1.3 (0x0304)
    exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x03, 0x02, 0x03, 0x04]);

    // 3. supported_groups (0x000A): x25519 (0x001D)
    exts.extend_from_slice(&[0x00, 0x0A, 0x00, 0x04, 0x00, 0x02, 0x00, 0x1D]);

    // 4. signature_algorithms (0x000D): ECDSA-P256, RSA-PSS-256/384, RSA-PKCS1-256/384, Ed25519
    exts.extend_from_slice(&[
        0x00, 0x0D, 0x00, 0x0E, 0x00, 0x0C,
        0x04, 0x03, // ecdsa_secp256r1_sha256
        0x08, 0x04, // rsa_pss_rsae_sha256
        0x08, 0x05, // rsa_pss_rsae_sha384
        0x04, 0x01, // rsa_pkcs1_sha256
        0x05, 0x01, // rsa_pkcs1_sha384
        0x08, 0x07, // ed25519
    ]);

    // 5. key_share (0x0033): X25519 (0x001D, 32 bytes)
    exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x26, 0x00, 0x24, 0x00, 0x1D, 0x00, 0x20]);
    exts.extend_from_slice(x25519_pub);

    // 6. ALPN (0x0010): http/1.1
    exts.extend_from_slice(&[0x00, 0x10, 0x00, 0x0B, 0x00, 0x09, 0x08]);
    exts.extend_from_slice(b"http/1.1");

    let mut body = Vec::with_capacity(128 + exts.len());
    body.extend_from_slice(&[0x03, 0x03]); // legacy_version = TLS 1.2
    body.extend_from_slice(client_random);
    // 32-byte dummy legacy_session_id for middlebox compatibility
    let mut sess_id = [0u8; 32];
    fill_random(&mut sess_id);
    body.push(32);
    body.extend_from_slice(&sess_id);
    // Cipher suites (3 suites = 6 bytes)
    body.extend_from_slice(&6u16.to_be_bytes());
    body.extend_from_slice(&CS_AES_128_GCM_SHA256.to_be_bytes());
    body.extend_from_slice(&CS_AES_256_GCM_SHA384.to_be_bytes());
    body.extend_from_slice(&CS_CHACHA20_POLY1305_SHA256.to_be_bytes());
    // Compression methods: null
    body.extend_from_slice(&[0x01, 0x00]);
    // Extensions
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);

    // Handshake framing
    let mut hs = Vec::with_capacity(4 + body.len());
    hs.push(HS_CLIENT_HELLO);
    let bl = body.len() as u32;
    hs.push(((bl >> 16) & 0xFF) as u8);
    hs.push(((bl >> 8) & 0xFF) as u8);
    hs.push((bl & 0xFF) as u8);
    hs.extend_from_slice(&body);
    hs
}

fn parse_server_hello(sh_body: &[u8]) -> Result<(CipherSuite, [u8; 32]), &'static str> {
    if sh_body.len() < 38 {
        return Err("ServerHello too short");
    }
    let sid_len = sh_body[34] as usize;
    let off = 35 + sid_len;
    if off + 5 > sh_body.len() {
        return Err("ServerHello truncated");
    }
    let cs_u16 = u16::from_be_bytes([sh_body[off], sh_body[off + 1]]);
    let suite = CipherSuite::from_u16(cs_u16).ok_or("Unsupported TLS 1.3 cipher suite")?;
    let ext_len = u16::from_be_bytes([sh_body[off + 3], sh_body[off + 4]]) as usize;
    let mut p = off + 5;
    let end = (p + ext_len).min(sh_body.len());
    let mut server_pub: Option<[u8; 32]> = None;

    while p + 4 <= end {
        let etype = u16::from_be_bytes([sh_body[p], sh_body[p + 1]]);
        let elen = u16::from_be_bytes([sh_body[p + 2], sh_body[p + 3]]) as usize;
        p += 4;
        if p + elen > end {
            break;
        }
        if etype == 0x0033 && elen >= 36 {
            let group = u16::from_be_bytes([sh_body[p], sh_body[p + 1]]);
            let klen = u16::from_be_bytes([sh_body[p + 2], sh_body[p + 3]]) as usize;
            if group == 0x001D && klen == 32 && p + 4 + 32 <= end {
                let mut pk = [0u8; 32];
                pk.copy_from_slice(&sh_body[p + 4..p + 36]);
                server_pub = Some(pk);
            }
        }
        p += elen;
    }

    let pk = server_pub.ok_or("ServerHello missing X25519 key_share")?;
    Ok((suite, pk))
}

#[derive(Debug)]
pub struct Tls13Error;

impl embedded_io::Error for Tls13Error {
    fn kind(&self) -> embedded_io::ErrorKind {
        embedded_io::ErrorKind::Other
    }
}

pub struct Tls13Stream<S> {
    inner: S,
    client_app: TrafficKeys,
    server_app: TrafficKeys,
    rx_plain: VecDeque<u8>,
    eof: bool,
    pub cipher_name: &'static str,
}

impl<S: IoRead + IoWrite> Tls13Stream<S> {
    pub fn inner_mut(&mut self) -> &mut S {
        &mut self.inner
    }

    pub fn has_rx_plain(&self) -> bool {
        !self.rx_plain.is_empty() || self.eof
    }

    pub fn connect(mut inner: S, host: &str) -> Result<Self, &'static str> {
        let mut client_random = [0u8; 32];
        let mut priv_bytes = [0u8; 32];
        fill_random(&mut client_random);
        fill_random(&mut priv_bytes);

        let secret = StaticSecret::from(priv_bytes);
        let pub_key = PublicKey::from(&secret);
        let client_hello = build_client_hello(host, &client_random, pub_key.as_bytes());

        // Send ClientHello record (legacy record version 0x0301)
        let mut ch_rec = Vec::with_capacity(5 + client_hello.len());
        ch_rec.push(CT_HANDSHAKE);
        ch_rec.extend_from_slice(&[0x03, 0x01]);
        ch_rec.extend_from_slice(&(client_hello.len() as u16).to_be_bytes());
        ch_rec.extend_from_slice(&client_hello);
        write_all_io(&mut inner, &ch_rec)?;

        let mut transcript = Vec::with_capacity(4096);
        transcript.extend_from_slice(&client_hello);

        // Read ServerHello (skipping any ChangeCipherSpec)
        let (suite, server_pub_bytes) = loop {
            let (ct, _hdr, body) = read_raw_record(&mut inner)?;
            if ct == CT_CHANGE_CIPHER_SPEC {
                continue;
            }
            if ct == CT_ALERT {
                return Err("TLS server sent Alert before ServerHello");
            }
            if ct != CT_HANDSHAKE || body.len() < 4 || body[0] != HS_SERVER_HELLO {
                return Err("Expected TLS ServerHello");
            }
            let hs_len = ((body[1] as usize) << 16) | ((body[2] as usize) << 8) | (body[3] as usize);
            if 4 + hs_len > body.len() {
                return Err("Truncated ServerHello");
            }
            let sh_msg = &body[..4 + hs_len];
            let parsed = parse_server_hello(&sh_msg[4..])?;
            transcript.extend_from_slice(sh_msg);
            break parsed;
        };

        // Compute X25519 shared secret & TLS 1.3 Handshake Key Schedule (RFC 8446 Section 7.1)
        let shared = secret.diffie_hellman(&PublicKey::from(server_pub_bytes));
        let zeros = vec![0u8; suite.hash_len()];
        let early_secret = hkdf_extract(suite, &zeros, &zeros);
        let derived1 = derive_secret(suite, &early_secret, b"derived", &[]);
        let hs_secret = hkdf_extract(suite, &derived1, shared.as_bytes());

        let c_hs_secret = derive_secret(suite, &hs_secret, b"c hs traffic", &transcript);
        let s_hs_secret = derive_secret(suite, &hs_secret, b"s hs traffic", &transcript);

        let mut client_hs_keys = TrafficKeys::from_secret(suite, &c_hs_secret);
        let mut server_hs_keys = TrafficKeys::from_secret(suite, &s_hs_secret);

        // Read encrypted server handshake messages until Server Finished (handles any fragmentation!)
        let mut hs_buf: Vec<u8> = Vec::new();
        let mut got_server_finished = false;

        while !got_server_finished {
            let (ct, hdr5, body) = read_raw_record(&mut inner)?;
            if ct == CT_CHANGE_CIPHER_SPEC {
                continue;
            }
            if ct == CT_ALERT {
                return Err("TLS server alert during handshake");
            }
            if ct != CT_APP_DATA {
                return Err("Unexpected plaintext record during encrypted handshake");
            }
            let (inner_ct, plain) = server_hs_keys.decrypt_record(&hdr5, &body)?;
            if inner_ct == CT_ALERT {
                return Err("TLS encrypted alert during handshake");
            }
            if inner_ct != CT_HANDSHAKE {
                continue;
            }
            const MAX_HS_BUF: usize = 256 * 1024;
            if hs_buf.len().saturating_add(plain.len()) > MAX_HS_BUF {
                return Err("TLS handshake buffer limit exceeded");
            }
            hs_buf.extend_from_slice(&plain);

            // Parse complete handshake messages from `hs_buf`
            while hs_buf.len() >= 4 {
                let mtype = hs_buf[0];
                let mlen = ((hs_buf[1] as usize) << 16) | ((hs_buf[2] as usize) << 8) | (hs_buf[3] as usize);
                if 4 + mlen > MAX_HS_BUF {
                    return Err("TLS handshake message too large");
                }
                if hs_buf.len() < 4 + mlen {
                    break;
                }
                let msg: Vec<u8> = hs_buf.drain(..4 + mlen).collect();
                if mtype == HS_FINISHED {
                    let mut s_fin_key = vec![0u8; suite.hash_len()];
                    hkdf_expand_label(suite, &s_hs_secret, b"finished", &[], &mut s_fin_key);
                    let th_sfin = transcript_hash(suite, &transcript);
                    let expected = hmac_sign(suite, &s_fin_key, &th_sfin);
                    let got = &msg[4..];
                    let mut diff = (expected.len() != got.len()) as u8;
                    for (&a, &b) in expected.iter().zip(got.iter()) {
                        diff |= a ^ b;
                    }
                    if diff != 0 {
                        return Err("TLS Server Finished MAC mismatch");
                    }
                    transcript.extend_from_slice(&msg);
                    got_server_finished = true;
                    break;
                }
                transcript.extend_from_slice(&msg);
            }
        }

        // Derive Application Traffic Secrets (RFC 8446 Section 7.1)
        let derived2 = derive_secret(suite, &hs_secret, b"derived", &[]);
        let master_secret = hkdf_extract(suite, &derived2, &zeros);
        let c_app_secret = derive_secret(suite, &master_secret, b"c ap traffic", &transcript);
        let s_app_secret = derive_secret(suite, &master_secret, b"s ap traffic", &transcript);

        // Send Client Finished (encrypted with client handshake keys)
        let mut fin_key = vec![0u8; suite.hash_len()];
        hkdf_expand_label(suite, &c_hs_secret, b"finished", &[], &mut fin_key);
        let th_fin = transcript_hash(suite, &transcript);
        let verify_data = hmac_sign(suite, &fin_key, &th_fin);

        let mut fin_msg = Vec::with_capacity(4 + verify_data.len());
        fin_msg.push(HS_FINISHED);
        let vl = verify_data.len() as u32;
        fin_msg.push(((vl >> 16) & 0xFF) as u8);
        fin_msg.push(((vl >> 8) & 0xFF) as u8);
        fin_msg.push((vl & 0xFF) as u8);
        fin_msg.extend_from_slice(&verify_data);

        // Send dummy ChangeCipherSpec (middlebox compat) + encrypted Client Finished
        let _ = write_all_io(&mut inner, &[CT_CHANGE_CIPHER_SPEC, 0x03, 0x03, 0x00, 0x01, 0x01]);
        let fin_rec = client_hs_keys.encrypt_record(CT_HANDSHAKE, &fin_msg);
        write_all_io(&mut inner, &fin_rec)?;

        Ok(Self {
            inner,
            client_app: TrafficKeys::from_secret(suite, &c_app_secret),
            server_app: TrafficKeys::from_secret(suite, &s_app_secret),
            rx_plain: VecDeque::new(),
            eof: false,
            cipher_name: suite.name(),
        })
    }
}

impl<S> ErrorType for Tls13Stream<S> {
    type Error = Tls13Error;
}

impl<S: IoRead + IoWrite> IoWrite for Tls13Stream<S> {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        if buf.is_empty() {
            return Ok(0);
        }
        let chunk = buf.len().min(16000);
        let rec = self.client_app.encrypt_record(CT_APP_DATA, &buf[..chunk]);
        write_all_io(&mut self.inner, &rec).map_err(|_| Tls13Error)?;
        Ok(chunk)
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl<S: IoRead + IoWrite> IoRead for Tls13Stream<S> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        while self.rx_plain.is_empty() && !self.eof {
            let Ok((ct, hdr5, body)) = read_raw_record(&mut self.inner) else {
                self.eof = true;
                break;
            };
            if ct == CT_CHANGE_CIPHER_SPEC {
                continue;
            }
            if ct == CT_ALERT {
                self.eof = true;
                break;
            }
            if ct != CT_APP_DATA {
                continue;
            }
            let Ok((inner_ct, plain)) = self.server_app.decrypt_record(&hdr5, &body) else {
                self.eof = true;
                break;
            };
            match inner_ct {
                CT_APP_DATA => {
                    self.rx_plain.extend(plain);
                }
                CT_HANDSHAKE => {
                    // Ignore post-handshake NewSessionTicket
                    let _ = HS_NEW_SESSION_TICKET;
                }
                CT_ALERT => {
                    self.eof = true;
                    break;
                }
                _ => {}
            }
        }

        let mut n = 0;
        while n < buf.len() {
            if let Some(b) = self.rx_plain.pop_front() {
                buf[n] = b;
                n += 1;
            } else {
                break;
            }
        }
        Ok(n)
    }
}
