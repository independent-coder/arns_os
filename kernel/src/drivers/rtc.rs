use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use x86_64::instructions::interrupts as cpu_interrupts;
use x86_64::instructions::port::Port;

/// Active timezone offset from UTC in minutes (e.g. -300 = EST / UTC-5, +60 = CET / UTC+1).
static TZ_OFFSET_MINS: AtomicI32 = AtomicI32::new(0);
/// Lock-free up-to-8-byte ASCII timezone label (default: "UTC").
static TZ_LABEL_PACKED: AtomicU64 = AtomicU64::new(pack_label("UTC"));

const TZ_FILE: &str = ".arns_tz";

const fn pack_label(s: &str) -> u64 {
    let b = s.as_bytes();
    let mut v = 0u64;
    let mut i = 0;
    while i < b.len() && i < 8 {
        v |= (b[i] as u64) << (i * 8);
        i += 1;
    }
    v
}

/// Built-in timezone presets: `(short_code, offset_minutes, alias_or_city)`.
pub const TZ_PRESETS: &[(&str, i32, &str)] = &[
    ("UTC",   0,    "GMT / Coordinated Universal Time"),
    ("HST",  -600,  "Pacific/Honolulu (UTC-10)"),
    ("AKST", -540,  "America/Anchorage (UTC-9)"),
    ("PST",  -480,  "America/Los_Angeles, Vancouver (UTC-8)"),
    ("PDT",  -420,  "Pacific Daylight Time (UTC-7)"),
    ("MST",  -420,  "America/Denver, Calgary (UTC-7)"),
    ("MDT",  -360,  "Mountain Daylight Time (UTC-6)"),
    ("CST",  -360,  "America/Chicago, Winnipeg (UTC-6)"),
    ("CDT",  -300,  "Central Daylight Time (UTC-5)"),
    ("EST",  -300,  "America/Toronto, Montreal, New_York (UTC-5)"),
    ("EDT",  -240,  "Eastern Daylight Time (UTC-4)"),
    ("AST",  -240,  "America/Halifax (UTC-4)"),
    ("NST",  -210,  "America/St_Johns (UTC-3:30)"),
    ("BRT",  -180,  "America/Sao_Paulo (UTC-3)"),
    ("WET",   0,    "Europe/London, Lisbon (UTC+0)"),
    ("BST",   60,   "British Summer Time (UTC+1)"),
    ("CET",   60,   "Europe/Paris, Berlin, Brussels (UTC+1)"),
    ("CEST",  120,  "Central European Summer Time (UTC+2)"),
    ("EET",   120,  "Europe/Athens, Helsinki (UTC+2)"),
    ("MSK",   180,  "Europe/Moscow (UTC+3)"),
    ("GST",   240,  "Asia/Dubai (UTC+4)"),
    ("IST",   330,  "Asia/Kolkata (UTC+5:30)"),
    ("ICT",   420,  "Asia/Bangkok (UTC+7)"),
    ("SGT",   480,  "Asia/Singapore, Shanghai (UTC+8)"),
    ("JST",   540,  "Asia/Tokyo (UTC+9)"),
    ("KST",   540,  "Asia/Seoul (UTC+9)"),
    ("AEST",  600,  "Australia/Sydney (UTC+10)"),
    ("NZST",  720,  "Pacific/Auckland (UTC+12)"),
];

/// Current timezone offset from UTC in minutes.
#[inline]
pub fn tz_offset_minutes() -> i32 {
    TZ_OFFSET_MINS.load(Ordering::Relaxed)
}

/// Short timezone label (e.g. `"UTC"`, `"EST"`, `"CET"`, `"UTC-5"`).
pub fn tz_label() -> String {
    let v = TZ_LABEL_PACKED.load(Ordering::Relaxed);
    let mut s = String::with_capacity(8);
    for i in 0..8 {
        let c = ((v >> (i * 8)) & 0xFF) as u8;
        if c == 0 {
            break;
        }
        s.push(c as char);
    }
    if s.is_empty() {
        String::from("UTC")
    } else {
        s
    }
}

/// Formatted numeric offset string like `"UTC-05:00"` or `"UTC+05:30"`.
pub fn tz_offset_str() -> String {
    let mins = tz_offset_minutes();
    let sign = if mins < 0 { '-' } else { '+' };
    let abs = mins.unsigned_abs();
    format!("UTC{}{:02}:{:02}", sign, abs / 60, abs % 60)
}

fn parse_tz_spec(spec: &str) -> Option<(String, i32)> {
    let raw = spec.trim();
    if raw.is_empty() {
        return None;
    }
    let up = raw.to_ascii_uppercase();
    if up == "UTC" || up == "GMT" || up == "Z" {
        return Some((String::from("UTC"), 0));
    }
    // 1. Direct match on preset code
    for &(code, off, _) in TZ_PRESETS {
        if up == code {
            return Some((String::from(code), off));
        }
    }
    // 2. Match common city / IANA names (e.g. "America/Montreal", "montreal", "paris", "tokyo")
    let city = up.rsplit('/').next().unwrap_or(&up);
    let city_match: Option<(&str, i32)> = match city {
        "TORONTO" | "MONTREAL" | "OTTAWA" | "QUEBEC" | "NEW_YORK" | "NEWYORK" | "MIAMI" | "BOSTON" => Some(("EST", -300)),
        "HALIFAX" | "MONCTON" => Some(("AST", -240)),
        "ST_JOHNS" | "NEWFOUNDLAND" => Some(("NST", -210)),
        "CHICAGO" | "WINNIPEG" | "MEXICO_CITY" | "DALLAS" => Some(("CST", -360)),
        "DENVER" | "CALGARY" | "EDMONTON" | "PHOENIX" => Some(("MST", -420)),
        "LOS_ANGELES" | "VANCOUVER" | "SEATTLE" | "SAN_FRANCISCO" => Some(("PST", -480)),
        "ANCHORAGE" | "ALASKA" => Some(("AKST", -540)),
        "HONOLULU" | "HAWAII" => Some(("HST", -600)),
        "SAO_PAULO" | "BUENOS_AIRES" => Some(("BRT", -180)),
        "LONDON" | "DUBLIN" | "LISBON" => Some(("WET", 0)),
        "PARIS" | "BERLIN" | "BRUSSELS" | "AMSTERDAM" | "MADRID" | "ROME" | "ZURICH" => Some(("CET", 60)),
        "ATHENS" | "HELSINKI" | "BUCHAREST" | "CAIRO" => Some(("EET", 120)),
        "MOSCOW" | "ISTANBUL" => Some(("MSK", 180)),
        "DUBAI" => Some(("GST", 240)),
        "KOLKATA" | "MUMBAI" | "DELHI" | "INDIA" => Some(("IST", 330)),
        "BANGKOK" | "HANOI" | "JAKARTA" => Some(("ICT", 420)),
        "SINGAPORE" | "SHANGHAI" | "BEIJING" | "HONG_KONG" | "TAIPEI" | "PERTH" => Some(("SGT", 480)),
        "TOKYO" => Some(("JST", 540)),
        "SEOUL" => Some(("KST", 540)),
        "SYDNEY" | "MELBOURNE" | "BRISBANE" => Some(("AEST", 600)),
        "AUCKLAND" => Some(("NZST", 720)),
        _ => None,
    };
    if let Some((code, off)) = city_match {
        return Some((String::from(code), off));
    }

    // 3. Parse numeric offset: "-5", "+1", "UTC-5", "GMT+05:30", "-04:00"
    let stripped = up
        .strip_prefix("UTC")
        .or_else(|| up.strip_prefix("GMT"))
        .unwrap_or(&up)
        .trim();
    if stripped.is_empty() {
        return Some((String::from("UTC"), 0));
    }
    let (sign, rest) = if let Some(r) = stripped.strip_prefix('-') {
        (-1i32, r)
    } else if let Some(r) = stripped.strip_prefix('+') {
        (1i32, r)
    } else {
        (1i32, stripped)
    };
    let (hrs, mins) = if let Some((h_str, m_str)) = rest.split_once(':') {
        (h_str.parse::<i32>().ok()?, m_str.parse::<i32>().ok()?)
    } else {
        (rest.parse::<i32>().ok()?, 0i32)
    };
    if hrs > 14 || mins < 0 || mins > 59 {
        return None;
    }
    let total = sign * (hrs * 60 + mins);
    if total < -12 * 60 || total > 14 * 60 {
        return None;
    }
    let label = if total == 0 {
        String::from("UTC")
    } else if mins == 0 {
        format!("UTC{}{}", if sign < 0 { '-' } else { '+' }, hrs)
    } else {
        format!("UTC{}{}:{:02}", if sign < 0 { '-' } else { '+' }, hrs, mins)
    };
    Some((label, total))
}

/// Set active timezone from a preset (`EST`, `CET`, `America/Montreal`) or offset (`-5`, `UTC+2`, `+5:30`).
pub fn set_timezone(spec: &str, persist: bool) -> Result<(String, i32), &'static str> {
    let (label, mins) = parse_tz_spec(spec)
        .ok_or("Invalid timezone (try: UTC, EST, EDT, CET, PST, Montreal, -5, +1, +5:30)")?;
    TZ_OFFSET_MINS.store(mins, Ordering::Relaxed);
    TZ_LABEL_PACKED.store(pack_label(&label), Ordering::Relaxed);
    if persist {
        crate::ramfs::write(TZ_FILE, label.as_bytes());
    }
    Ok((label, mins))
}

/// Load persisted timezone from ArnsFS `.arns_tz` on boot.
pub fn load_saved_timezone() {
    if let Some(bytes) = crate::ramfs::read(TZ_FILE) {
        if let Ok(s) = core::str::from_utf8(&bytes) {
            let _ = set_timezone(s.trim(), false);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl DateTime {
    /// Convert civil UTC DateTime to Unix timestamp (seconds since 1970-01-01 00:00:00).
    /// Howard Hinnant's branchless civil-from-days algorithm (`#![no_std]`, exact 1970..2099).
    pub fn to_unix_secs(&self) -> u64 {
        let mut y = self.year as i64;
        let m = (self.month as i64).clamp(1, 12);
        let d = (self.day as i64).clamp(1, 31);
        if m <= 2 {
            y -= 1;
        }
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as u64;
        let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
        let doy = (153 * mp + 2) / 5 + (d as u64) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146097 + (doe as i64) - 719468;
        if days < 0 {
            return 0;
        }
        (days as u64) * 86400
            + (self.hour as u64).min(23) * 3600
            + (self.minute as u64).min(59) * 60
            + (self.second as u64).min(59)
    }

    /// Convert Unix timestamp (seconds since 1970-01-01) back to civil DateTime.
    pub fn from_unix_secs(ts: u64) -> Self {
        let secs_of_day = ts % 86400;
        let hour = (secs_of_day / 3600) as u8;
        let minute = ((secs_of_day % 3600) / 60) as u8;
        let second = (secs_of_day % 60) as u8;

        let z = (ts / 86400) as i64 + 719468;
        let era = if z >= 0 { z } else { z - 146096 } / 146097;
        let doe = (z - era * 146097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let mut y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
        if m <= 2 {
            y += 1;
        }
        DateTime {
            year: y.clamp(1970, 9999) as u16,
            month: m,
            day: d,
            hour,
            minute,
            second,
        }
    }

    /// Convert UTC Unix timestamp (seconds since 1970-01-01) to local DateTime using active timezone.
    pub fn from_unix_secs_local(ts: u64) -> Self {
        let off_secs = (tz_offset_minutes() as i64) * 60;
        let shifted = (ts as i64).saturating_add(off_secs).max(0) as u64;
        Self::from_unix_secs(shifted)
    }

    /// Convert Windows NTFS FILETIME (100-ns ticks since 1601-01-01) to Unix seconds.
    pub fn unix_from_ntfs_filetime(ft: u64) -> u64 {
        const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
        let secs = ft / 10_000_000;
        secs.saturating_sub(EPOCH_DIFF_SECS)
    }

    /// Convert FAT32 16-bit date & time fields to Unix seconds.
    pub fn unix_from_fat_dos(dos_date: u16, dos_time: u16) -> u64 {
        if dos_date == 0 {
            return 0;
        }
        let year = 1980 + ((dos_date >> 9) & 0x7F);
        let month = ((dos_date >> 5) & 0x0F) as u8;
        let day = (dos_date & 0x1F) as u8;
        let hour = ((dos_time >> 11) & 0x1F) as u8;
        let minute = ((dos_time >> 5) & 0x3F) as u8;
        let second = ((dos_time & 0x1F) * 2) as u8;
        DateTime { year, month, day, hour, minute, second }.to_unix_secs()
    }

    /// Parse FTP `YYYYMMDDHHMMSS` timestamp (used by `MFMT`).
    pub fn from_ftp_ymd(s: &str) -> Option<Self> {
        let b = s.trim().as_bytes();
        if b.len() < 14 || !b[..14].iter().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let p2 = |i: usize| -> u8 { (b[i] - b'0') * 10 + (b[i + 1] - b'0') };
        let year = (p2(0) as u16) * 100 + (p2(2) as u16);
        let month = p2(4);
        let day = p2(6);
        let hour = p2(8);
        let minute = p2(10);
        let second = p2(12);
        if year < 1970 || month < 1 || month > 12 || day < 1 || day > 31 || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        Some(DateTime { year, month, day, hour, minute, second })
    }

    /// Format as `YYYYMMDDHHMMSS` for FTP `MDTM` / `MFMT`.
    pub fn format_ftp_mdtm(&self) -> String {
        format!(
            "{:04}{:02}{:02}{:02}{:02}{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// Format as UNIX `LIST` timestamp: `Dec 14 21:34` (if current year) or `Dec 14  2025`.
    pub fn format_ftp_list(&self, current_year: u16) -> String {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun",
            "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let mon = MONTHS[(self.month.clamp(1, 12) - 1) as usize];
        if self.year == current_year {
            format!("{} {:>2} {:02}:{:02}", mon, self.day, self.hour, self.minute)
        } else {
            format!("{} {:>2}  {:04}", mon, self.day, self.year)
        }
    }

    /// Format as compact `YYYY-MM-DD HH:MM` for `ls` and Explorer.
    pub fn format_short(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute
        )
    }
}

/// Current RTC time as true UTC Unix seconds.
pub fn now_unix_secs() -> u64 {
    read_datetime_utc().to_unix_secs()
}

fn read_cmos(reg: u8) -> u8 {
    unsafe {
        let mut addr = Port::<u8>::new(0x70);
        let mut data = Port::<u8>::new(0x71);
        addr.write(reg);
        data.read()
    }
}

fn is_updating() -> bool {
    (read_cmos(0x0A) & 0x80) != 0
}

#[inline]
fn bcd_to_bin(val: u8) -> u8 {
    (val & 0x0F) + ((val >> 4) * 10)
}

/// Read raw hardware CMOS RTC time (UTC).
pub fn read_datetime_utc() -> DateTime {
    cpu_interrupts::without_interrupts(|| {
        // Wait until RTC update is not in progress
        while is_updating() {
            core::hint::spin_loop();
        }

        let mut sec = read_cmos(0x00);
        let mut min = read_cmos(0x02);
        let mut hour = read_cmos(0x04);
        let mut day = read_cmos(0x07);
        let mut month = read_cmos(0x08);
        let mut year = read_cmos(0x09);
        let reg_b = read_cmos(0x0B);

        // Convert BCD to binary if needed
        if (reg_b & 0x04) == 0 {
            sec = bcd_to_bin(sec);
            min = bcd_to_bin(min);
            hour = ((hour & 0x0F) + (((hour & 0x70) >> 4) * 10)) | (hour & 0x80);
            day = bcd_to_bin(day);
            month = bcd_to_bin(month);
            year = bcd_to_bin(year);
        }

        // Convert 12-hour clock to 24-hour clock if needed
        if (reg_b & 0x02) == 0 && (hour & 0x80) != 0 {
            hour = ((hour & 0x7F) + 12) % 24;
        }

        DateTime {
            year: 2000 + year as u16,
            month,
            day,
            hour,
            minute: min,
            second: sec,
        }
    })
}

/// Read current local DateTime (CMOS UTC shifted by the active timezone offset).
pub fn read_datetime() -> DateTime {
    let utc = read_datetime_utc();
    let off = tz_offset_minutes();
    if off == 0 {
        return utc;
    }
    DateTime::from_unix_secs_local(utc.to_unix_secs())
}
