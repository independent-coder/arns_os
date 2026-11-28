use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;
use x86_64::instructions::port::Port;
use core::sync::atomic::{AtomicBool, Ordering};

const PIT_BASE_HZ: u32 = 1_193_182;
const QUEUE_CAP: usize = 16;

struct Sequencer {
    queue: [(u32, u16); QUEUE_CAP], // (frequency_hz, duration_in_60hz_ticks); 0 Hz = rest
    head: usize,
    len: usize,
    remaining: u16,
    playing: bool,
}

impl Sequencer {
    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.remaining = 0;
    }

    fn push(&mut self, freq: u32, ticks: u16) {
        if self.len < QUEUE_CAP && ticks > 0 {
            let tail = (self.head + self.len) % QUEUE_CAP;
            self.queue[tail] = (freq, ticks);
            self.len += 1;
        }
    }

    fn start_next(&mut self) {
        if self.len == 0 {
            if self.playing {
                mute_hw();
                self.playing = false;
            }
            return;
        }

        let (freq, ticks) = self.queue[self.head];
        self.head = (self.head + 1) % QUEUE_CAP;
        self.len -= 1;
        self.remaining = ticks;
        self.playing = true;

        if freq == 0 {
            mute_hw();
        } else {
            set_freq_hw(freq);
        }
    }
}

static SEQUENCER: Mutex<Sequencer> = Mutex::new(Sequencer {
    queue: [(0, 0); QUEUE_CAP],
    head: 0,
    len: 0,
    remaining: 0,
    playing: false,
});

static MUTED: AtomicBool = AtomicBool::new(false);

pub fn is_muted() -> bool {
    MUTED.load(Ordering::Relaxed)
}

pub fn set_muted(muted: bool) {
    MUTED.store(muted, Ordering::Relaxed);
    if muted {
        cpu_interrupts::without_interrupts(|| {
            let mut seq = SEQUENCER.lock();
            seq.clear();
            seq.playing = false;
            mute_hw();
        });
    }
}

fn set_freq_hw(freq: u32) {
    if !(20..=20_000).contains(&freq) {
        mute_hw();
        return;
    }

    let divisor = (PIT_BASE_HZ / freq) as u16;
    unsafe {
        let mut cmd = Port::<u8>::new(0x43);
        let mut ch2 = Port::<u8>::new(0x42);
        let mut speaker = Port::<u8>::new(0x61);

        // 0xB6 = Channel 2 | Lo/Hi byte | Mode 3 Square Wave | Binary
        cmd.write(0xB6);
        ch2.write((divisor & 0xFF) as u8);
        ch2.write(((divisor >> 8) & 0xFF) as u8);

        // Set bits 0 & 1 on port 0x61 to connect PIT Channel 2 to the speaker
        let val = speaker.read();
        if (val & 0x03) != 0x03 {
            speaker.write(val | 0x03);
        }
    }
}

fn mute_hw() {
    unsafe {
        let mut speaker = Port::<u8>::new(0x61);
        let val = speaker.read();
        speaker.write(val & 0xFC);
    }
}

pub fn play_tone(freq: u32, ms: u32) {
    let ticks = ((ms * 60) / 1000).clamp(1, u16::MAX as u32) as u16;
    play_sequence(&[(freq, ticks)]);
}

pub fn play_sequence(notes: &[(u32, u16)]) {
    if is_muted() {
        return;
    }
    cpu_interrupts::without_interrupts(|| {
        let mut seq = SEQUENCER.lock();
        seq.clear();
        for &(freq, ticks) in notes {
            seq.push(freq, ticks);
        }
        seq.start_next();
    });
}

pub fn start_tone(freq: u32) {
    if is_muted() {
        return;
    }
    cpu_interrupts::without_interrupts(|| {
        let mut seq = SEQUENCER.lock();
        seq.clear();
        seq.playing = false;
        set_freq_hw(freq);
    });
}

pub fn stop_tone() {
    cpu_interrupts::without_interrupts(|| {
        let mut seq = SEQUENCER.lock();
        seq.clear();
        seq.playing = false;
        mute_hw();
    });
}

pub fn tick() {
    cpu_interrupts::without_interrupts(|| {
        let mut seq = SEQUENCER.lock();
        if seq.remaining > 0 {
            seq.remaining -= 1;
            if seq.remaining > 0 {
                return;
            }
        }
        seq.start_next();
    });
}

// --- Built-in SFX & Chimes ---

pub fn play_boot_chime() {
    // Rising C-major arpeggio: C5 -> E5 -> G5 -> C6
    play_sequence(&[(523, 5), (659, 5), (784, 5), (1047, 10)]);
}

pub fn play_eat() {
    // Quick retro pickup blip
    play_sequence(&[(587, 3), (880, 4)]);
}

pub fn play_game_over() {
    // Classic descending fail notes
    play_sequence(&[(392, 8), (0, 2), (311, 8), (0, 2), (261, 18)]);
}