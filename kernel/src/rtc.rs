use x86_64::instructions::interrupts as cpu_interrupts;
use x86_64::instructions::port::Port;

#[derive(Debug, Clone, Copy)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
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
