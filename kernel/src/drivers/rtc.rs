use alloc::format;
use alloc::string::String;
use x86_64::instructions::interrupts as cpu_interrupts;
use x86_64::instructions::port::Port;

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

/// Current RTC time as Unix seconds.
pub fn now_unix_secs() -> u64 {
    read_datetime().to_unix_secs()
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

pub fn read_datetime() -> DateTime {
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
