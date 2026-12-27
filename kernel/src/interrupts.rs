use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use pc_keyboard::{DecodedKey, HandleControl, KeyCode, KeyEvent, KeyState, Keyboard, ScancodeSet1, layouts};
use pic8259::ChainedPics;
use spin::{Lazy, Mutex};
use x86_64::instructions::port::Port;
use x86_64::structures::idt::{InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode};

use crate::println;

pub const PIC_1_OFFSET: u8 = 32;
pub const PIC_2_OFFSET: u8 = PIC_1_OFFSET + 8;

pub static PICS: Mutex<ChainedPics> =
    Mutex::new(unsafe { ChainedPics::new(PIC_1_OFFSET, PIC_2_OFFSET) });

static TICKS: AtomicU64 = AtomicU64::new(0);
static KBD_IRQS: AtomicU64 = AtomicU64::new(0);
static MOUSE_IRQS: AtomicU64 = AtomicU64::new(0);
static CPU_LOAD_PERMILLE: AtomicU64 = AtomicU64::new(0);
static LAST_CPU_SAMPLE_TICK: AtomicU64 = AtomicU64::new(0);
static TSC_PER_MS: AtomicU64 = AtomicU64::new(2_000_000);

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

pub fn kbd_irqs() -> u64 {
    KBD_IRQS.load(Ordering::Relaxed)
}

pub fn mouse_irqs() -> u64 {
    MOUSE_IRQS.load(Ordering::Relaxed)
}

pub fn set_cpu_load_permille(permille: u64) {
    CPU_LOAD_PERMILLE.store(permille.min(1000), Ordering::Relaxed);
    LAST_CPU_SAMPLE_TICK.store(TICKS.load(Ordering::Relaxed), Ordering::Relaxed);
}

pub fn cpu_load_permille() -> u64 {
    let last = LAST_CPU_SAMPLE_TICK.load(Ordering::Relaxed);
    let now = TICKS.load(Ordering::Relaxed);
    if last > 0 && now.saturating_sub(last) > TIMER_HZ / 2 {
        return 1000;
    }
    CPU_LOAD_PERMILLE.load(Ordering::Relaxed)
}

pub fn set_tsc_per_ms(v: u64) {
    if v > 0 {
        TSC_PER_MS.store(v, Ordering::Relaxed);
    }
}

pub fn tsc_per_ms() -> u64 {
    TSC_PER_MS.load(Ordering::Relaxed).max(1)
}

pub const TIMER_HZ: u64 = 60;

pub fn init_pit(hz: u32) {
    const PIT_BASE_HZ: u32 = 1_193_182;
    let divisor = (PIT_BASE_HZ / hz).clamp(1, 65_535) as u16;

    unsafe {
        let mut cmd = Port::<u8>::new(0x43);
        let mut data = Port::<u8>::new(0x40);

        // 0x36 = Channel 0 (00) | Lo/Hi byte access (11) | Mode 3 Square Wave (011) | Binary (0)
        cmd.write(0x36);
        data.write((divisor & 0xFF) as u8);        // Low byte first
        data.write(((divisor >> 8) & 0xFF) as u8); // High byte second
    }
}

#[derive(Debug, Clone, Copy)]
#[repr(u8)]
pub enum InterruptIndex {
    Timer = PIC_1_OFFSET,
    Keyboard,
    Mouse = PIC_2_OFFSET + 4,
}

impl InterruptIndex {
    fn as_u8(self) -> u8 {
        self as u8
    }
}

static IDT: Lazy<InterruptDescriptorTable> = Lazy::new(|| {
    let mut idt = InterruptDescriptorTable::new();
    idt.breakpoint.set_handler_fn(breakpoint_handler);
    idt.divide_error.set_handler_fn(divide_error_handler);
    idt.invalid_opcode.set_handler_fn(invalid_opcode_handler);
    idt.general_protection_fault.set_handler_fn(gpf_handler);
    idt.page_fault.set_handler_fn(page_fault_handler);
    idt.double_fault.set_handler_fn(double_fault_handler);
    // Catch-all for spurious / unexpected PIC IRQs on real hardware (e.g. IRQ 7 / IRQ 15)
    for vec in PIC_1_OFFSET..(PIC_2_OFFSET + 8) {
        idt[vec].set_handler_fn(spurious_irq_handler);
    }
    idt[InterruptIndex::Timer.as_u8()].set_handler_fn(timer_interrupt_handler);
    idt[InterruptIndex::Keyboard.as_u8()].set_handler_fn(keyboard_interrupt_handler);
    idt[InterruptIndex::Mouse.as_u8()].set_handler_fn(mouse_interrupt_handler);
    idt[0xFE].set_handler_fn(smp_wakeup_ipi_handler);
    idt[0xFF].set_handler_fn(spurious_irq_handler);
    idt
});

extern "x86-interrupt" fn smp_wakeup_ipi_handler(_stack_frame: InterruptStackFrame) {
    crate::smp::lapic_eoi();
}

extern "x86-interrupt" fn spurious_irq_handler(_stack_frame: InterruptStackFrame) {
    // Ignore spurious / unmasked hardware IRQs safely
}

pub fn init_idt() {
    IDT.load();
}

extern "x86-interrupt" fn breakpoint_handler(stack_frame: InterruptStackFrame) {
    println!("EXCEPTION: BREAKPOINT\n{:#?}", stack_frame);
}

extern "x86-interrupt" fn divide_error_handler(stack_frame: InterruptStackFrame) {
    if (stack_frame.code_segment.0 & 3) == 3 || crate::user::is_in_user_mode() {
        crate::user::abort_current_user_process(
            "SIGFPE (Divide Error #DE)",
            -8,
            stack_frame.instruction_pointer.as_u64(),
            0,
        );
    }
    panic!("EXCEPTION: DIVIDE ERROR\n{:#?}", stack_frame);
}

extern "x86-interrupt" fn invalid_opcode_handler(stack_frame: InterruptStackFrame) {
    if (stack_frame.code_segment.0 & 3) == 3 || crate::user::is_in_user_mode() {
        crate::user::abort_current_user_process(
            "SIGILL (Invalid Opcode #UD)",
            -4,
            stack_frame.instruction_pointer.as_u64(),
            0,
        );
    }
    panic!("EXCEPTION: INVALID OPCODE\n{:#?}", stack_frame);
}

extern "x86-interrupt" fn gpf_handler(stack_frame: InterruptStackFrame, error_code: u64) {
    if (stack_frame.code_segment.0 & 3) == 3 || crate::user::is_in_user_mode() {
        crate::user::abort_current_user_process(
            "SIGBUS (General Protection Fault #GP)",
            -7,
            stack_frame.instruction_pointer.as_u64(),
            error_code,
        );
    }
    panic!(
        "EXCEPTION: GENERAL PROTECTION FAULT (err=0x{:X})\n{:#?}",
        error_code, stack_frame
    );
}

extern "x86-interrupt" fn page_fault_handler(
    stack_frame: InterruptStackFrame,
    error_code: PageFaultErrorCode,
) {
    let cr2 = x86_64::registers::control::Cr2::read_raw();
    if (stack_frame.code_segment.0 & 3) == 3 || crate::user::is_in_user_mode() {
        crate::user::abort_current_user_process(
            "SIGSEGV (Page Fault #PF)",
            -11,
            stack_frame.instruction_pointer.as_u64(),
            cr2,
        );
    }
    panic!(
        "EXCEPTION: PAGE FAULT (CR2=0x{:016X}, err={:?})\n{:#?}",
        cr2, error_code, stack_frame
    );
}

extern "x86-interrupt" fn double_fault_handler(
    stack_frame: InterruptStackFrame,
    _error_code: u64,
) -> ! {
    panic!("EXCEPTION: DOUBLE FAULT\n{:#?}", stack_frame);
}

extern "x86-interrupt" fn timer_interrupt_handler(_stack_frame: InterruptStackFrame) {
    TICKS.fetch_add(1, Ordering::Relaxed);
    unsafe {
        PICS.lock()
            .notify_end_of_interrupt(InterruptIndex::Timer.as_u8());
    }
    crate::sched::on_timer_tick();
}

const SCANCODE_QUEUE_SIZE: usize = 64;
static SCANCODE_BUF: [AtomicU8; SCANCODE_QUEUE_SIZE] = [const { AtomicU8::new(0) }; SCANCODE_QUEUE_SIZE];
static SCANCODE_HEAD: AtomicUsize = AtomicUsize::new(0);
static SCANCODE_TAIL: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn push_scancode(scancode: u8) {
    let head = SCANCODE_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) & (SCANCODE_QUEUE_SIZE - 1);
    if next != SCANCODE_TAIL.load(Ordering::Acquire) {
        SCANCODE_BUF[head].store(scancode, Ordering::Relaxed);
        SCANCODE_HEAD.store(next, Ordering::Release);
    }
}

#[inline]
pub fn inject_scancode(scancode: u8) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        push_scancode(scancode);
    });
}

#[inline]
pub fn pop_scancode() -> Option<u8> {
    crate::xhci::poll_hid();
    let tail = SCANCODE_TAIL.load(Ordering::Relaxed);
    if tail == SCANCODE_HEAD.load(Ordering::Acquire) {
        return None;
    }
    let scancode = SCANCODE_BUF[tail].load(Ordering::Relaxed);
    SCANCODE_TAIL.store((tail + 1) & (SCANCODE_QUEUE_SIZE - 1), Ordering::Release);
    Some(scancode)
}

pub fn drain_scancodes() {
    while pop_scancode().is_some() {}
}

pub fn wait_any_key() {
    let mut kb = Keyboard::new(
        ScancodeSet1::new(),
        layouts::Us104Key,
        HandleControl::Ignore,
    );
    let mut last_tick = ticks();
    loop {
        x86_64::instructions::hlt();
        let now = ticks();
        if now != last_tick {
            last_tick = now;
            crate::sound::tick();
        }
        while let Some(scancode) = pop_scancode() {
            if let Ok(Some(ev)) = kb.add_byte(scancode) {
                if ev.state == pc_keyboard::KeyState::Down {
                    return;
                }
            }
        }
    }
}

// ============================= KEYBOARD LOCALES, MODIFIERS & CLIPBOARD =============================

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum KeyboardLocale {
    Us = 0, // US QWERTY
    Ca = 1, // Canadian French / Québécois (QWERTY-FR)
    Fr = 2, // French AZERTY
}

static KEYBOARD_LOCALE: AtomicU8 = AtomicU8::new(KeyboardLocale::Us as u8);
static MOD_LSHIFT: AtomicBool = AtomicBool::new(false);
static MOD_RSHIFT: AtomicBool = AtomicBool::new(false);
static MOD_LCTRL: AtomicBool = AtomicBool::new(false);
static MOD_RCTRL: AtomicBool = AtomicBool::new(false);
static MOD_ALTGR: AtomicBool = AtomicBool::new(false);

static CLIPBOARD: Mutex<String> = Mutex::new(String::new());
static PROMPT_HISTORY: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn set_locale(loc: KeyboardLocale) {
    KEYBOARD_LOCALE.store(loc as u8, Ordering::Relaxed);
}

pub fn get_locale() -> KeyboardLocale {
    match KEYBOARD_LOCALE.load(Ordering::Relaxed) {
        1 => KeyboardLocale::Ca,
        2 => KeyboardLocale::Fr,
        _ => KeyboardLocale::Us,
    }
}

pub fn locale_code(loc: KeyboardLocale) -> &'static str {
    match loc {
        KeyboardLocale::Us => "us",
        KeyboardLocale::Ca => "ca",
        KeyboardLocale::Fr => "fr",
    }
}

pub fn locale_name(loc: KeyboardLocale) -> &'static str {
    match loc {
        KeyboardLocale::Us => "US QWERTY (en-US)",
        KeyboardLocale::Ca => "Canadian French / Quebecois (fr-CA)",
        KeyboardLocale::Fr => "French AZERTY (fr-FR)",
    }
}

pub fn shift_held() -> bool {
    MOD_LSHIFT.load(Ordering::Relaxed) || MOD_RSHIFT.load(Ordering::Relaxed)
}

pub fn ctrl_held() -> bool {
    MOD_LCTRL.load(Ordering::Relaxed) || MOD_RCTRL.load(Ordering::Relaxed)
}

pub fn altgr_held() -> bool {
    MOD_ALTGR.load(Ordering::Relaxed)
}

pub fn clipboard_set(text: &str) {
    let mut cb = CLIPBOARD.lock();
    cb.clear();
    cb.push_str(text);
}

pub fn clipboard_get() -> String {
    CLIPBOARD.lock().clone()
}

fn update_modifiers(ev: &KeyEvent) {
    let down = ev.state == KeyState::Down;
    match ev.code {
        KeyCode::LShift => MOD_LSHIFT.store(down, Ordering::Relaxed),
        KeyCode::RShift => MOD_RSHIFT.store(down, Ordering::Relaxed),
        KeyCode::LControl => MOD_LCTRL.store(down, Ordering::Relaxed),
        KeyCode::RControl => MOD_RCTRL.store(down, Ordering::Relaxed),
        KeyCode::RAltGr => MOD_ALTGR.store(down, Ordering::Relaxed),
        _ => {}
    }
}

fn remap_char_locale(ch: char) -> char {
    let loc = get_locale();
    if loc == KeyboardLocale::Us {
        return ch;
    }
    let altgr = altgr_held();
    match loc {
        KeyboardLocale::Ca => {
            if altgr {
                return match ch {
                    '2' | '@' => '@',
                    '3' | '#' => '#',
                    '7' | '&' => '{',
                    '8' | '*' => '[',
                    '9' | '(' => ']',
                    '0' | ')' => '}',
                    '-' | '_' => '\\',
                    '=' | '+' => '~',
                    '[' | '{' => '[',
                    ']' | '}' => ']',
                    '\'' | '"' => '{',
                    '\\' | '|' => '}',
                    '/' | '?' => '\\',
                    ',' | '<' => '<',
                    '.' | '>' => '>',
                    '`' | '~' => '\\',
                    _ => ch,
                };
            }
            match ch {
                '`' => '#',
                '~' => '|',
                '@' => '"',
                '#' => '/',
                '^' => '?',
                '[' => '^',
                '{' => '^',
                ']' => 'c',
                '}' => 'C',
                '\'' => 'e',
                '"' => 'E',
                '\\' => 'a',
                '|' => 'A',
                '<' => '\'',
                '>' => '.',
                '/' => 'e',
                '?' => 'E',
                _ => ch,
            }
        }
        KeyboardLocale::Fr => {
            if altgr {
                return match ch {
                    '2' | '@' => '~',
                    '3' | '#' => '#',
                    '4' | '$' => '{',
                    '5' | '%' => '[',
                    '6' | '^' => '|',
                    '7' | '&' => '`',
                    '8' | '*' => '\\',
                    '9' | '(' => '^',
                    '0' | ')' => '@',
                    '-' | '_' => ']',
                    '=' | '+' => '}',
                    _ => ch,
                };
            }
            match ch {
                'q' => 'a', 'Q' => 'A',
                'a' => 'q', 'A' => 'Q',
                'w' => 'z', 'W' => 'Z',
                'z' => 'w', 'Z' => 'W',
                ';' => 'm', ':' => 'M',
                'm' => ',', 'M' => '?',
                ',' => ';', '<' => '.',
                '.' => ':', '>' => '/',
                '/' => '!', '?' => '!',
                '1' => '&', '!' => '1',
                '2' => 'e', '@' => '2',
                '3' => '"', '#' => '3',
                '4' => '\'', '$' => '4',
                '5' => '(', '%' => '5',
                '6' => '-', '^' => '6',
                '7' => 'e', '&' => '7',
                '8' => '_', '*' => '8',
                '9' => 'c', '(' => '9',
                '0' => 'a', ')' => '0',
                '-' => ')', '_' => 'o',
                '\\' => '*', '|' => 'u',
                _ => ch,
            }
        }
        KeyboardLocale::Us => ch,
    }
}

fn decode_key_with_locale(
    kb: &mut Keyboard<layouts::Us104Key, ScancodeSet1>,
    ev: KeyEvent,
) -> Option<DecodedKey> {
    update_modifiers(&ev);
    kb.process_keyevent(ev).map(|k| match k {
        DecodedKey::Unicode(c) => DecodedKey::Unicode(remap_char_locale(c)),
        other => other,
    })
}

// ============================= UNIFIED LINE EDITOR (ARROWS / SELECTION / CLIPBOARD / UNDO) =============================

pub struct LineEditor {
    pub buf: Vec<u8>,
    pub cursor: usize,
    pub sel_anchor: Option<usize>,
    pub max_len: usize,
    undo_stack: Vec<(Vec<u8>, usize)>,
    redo_stack: Vec<(Vec<u8>, usize)>,
}

impl LineEditor {
    pub const fn new(max_len: usize) -> Self {
        Self {
            buf: Vec::new(),
            cursor: 0,
            sel_anchor: None,
            max_len,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        let a = self.sel_anchor?;
        if a == self.cursor {
            None
        } else if a < self.cursor {
            Some((a, self.cursor))
        } else {
            Some((self.cursor, a))
        }
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.cursor = 0;
        self.sel_anchor = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub fn set_text(&mut self, bytes: &[u8]) {
        self.push_undo();
        let take = bytes.len().min(self.max_len);
        self.buf.clear();
        self.buf.extend_from_slice(&bytes[..take]);
        self.cursor = self.buf.len();
        self.sel_anchor = None;
    }

    fn push_undo(&mut self) {
        if self.undo_stack.len() >= 64 {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push((self.buf.clone(), self.cursor));
        self.redo_stack.clear();
    }

    fn delete_selection_no_undo(&mut self) -> bool {
        if let Some((a, b)) = self.selection() {
            self.buf.drain(a..b);
            self.cursor = a;
            self.sel_anchor = None;
            true
        } else {
            false
        }
    }

    fn word_left(&self) -> usize {
        let mut p = self.cursor;
        while p > 0 && self.buf[p - 1] == b' ' {
            p -= 1;
        }
        while p > 0 && self.buf[p - 1] != b' ' {
            p -= 1;
        }
        p
    }

    fn word_right(&self) -> usize {
        let n = self.buf.len();
        let mut p = self.cursor;
        while p < n && self.buf[p] != b' ' {
            p += 1;
        }
        while p < n && self.buf[p] == b' ' {
            p += 1;
        }
        p
    }

    /// Handle a decoded key. Returns `true` if the visual line needs redraw.
    pub fn handle_edit_key(&mut self, key: DecodedKey) -> bool {
        let ctrl = ctrl_held();
        let shift = shift_held();

        if ctrl {
            if let DecodedKey::Unicode(c) = key {
                match c.to_ascii_lowercase() {
                    'a' => {
                        if !self.buf.is_empty() {
                            self.sel_anchor = Some(0);
                            self.cursor = self.buf.len();
                            return true;
                        }
                        return false;
                    }
                    'c' => {
                        let slice = if let Some((a, b)) = self.selection() {
                            &self.buf[a..b]
                        } else {
                            &self.buf[..]
                        };
                        if let Ok(s) = core::str::from_utf8(slice) {
                            clipboard_set(s);
                        }
                        return false;
                    }
                    'x' => {
                        let (a, b) = self.selection().unwrap_or((0, self.buf.len()));
                        if a < b {
                            if let Ok(s) = core::str::from_utf8(&self.buf[a..b]) {
                                clipboard_set(s);
                            }
                            self.push_undo();
                            self.buf.drain(a..b);
                            self.cursor = a;
                            self.sel_anchor = None;
                            return true;
                        }
                        return false;
                    }
                    'v' => {
                        let mut paste = if shift {
                            // Ctrl+Shift+V: pull from QEMU host clipboard bridge (10.0.2.2:19847)
                            crate::http::fetch_range_with_total("http://10.0.2.2:19847/clip", 0, 4096)
                                .ok()
                                .map(|(b, _)| String::from_utf8_lossy(&b).into_owned())
                                .unwrap_or_default()
                        } else {
                            clipboard_get()
                        };
                        if paste.is_empty() && !shift {
                            // Fallback: try host clipboard bridge if guest clipboard is empty
                            if let Ok((b, _)) = crate::http::fetch_range_with_total("http://10.0.2.2:19847/clip", 0, 4096) {
                                paste = String::from_utf8_lossy(&b).into_owned();
                            }
                        }
                        if !paste.is_empty() {
                            clipboard_set(&paste);
                            self.push_undo();
                            self.delete_selection_no_undo();
                            for b in paste.bytes() {
                                if b >= 0x20 && b <= 0x7E && self.buf.len() < self.max_len {
                                    self.buf.insert(self.cursor, b);
                                    self.cursor += 1;
                                }
                            }
                            return true;
                        }
                        return false;
                    }
                    'z' => {
                        if shift {
                            // Ctrl+Shift+Z -> Redo
                            if let Some((buf, cur)) = self.redo_stack.pop() {
                                self.undo_stack.push((self.buf.clone(), self.cursor));
                                self.buf = buf;
                                self.cursor = cur.min(self.buf.len());
                                self.sel_anchor = None;
                                return true;
                            }
                            return false;
                        }
                        if let Some((buf, cur)) = self.undo_stack.pop() {
                            self.redo_stack.push((self.buf.clone(), self.cursor));
                            self.buf = buf;
                            self.cursor = cur.min(self.buf.len());
                            self.sel_anchor = None;
                            return true;
                        }
                        return false;
                    }
                    'y' => {
                        if let Some((buf, cur)) = self.redo_stack.pop() {
                            self.undo_stack.push((self.buf.clone(), self.cursor));
                            self.buf = buf;
                            self.cursor = cur.min(self.buf.len());
                            self.sel_anchor = None;
                            return true;
                        }
                        return false;
                    }
                    _ => return false,
                }
            }
        }

        match key {
            DecodedKey::RawKey(KeyCode::ArrowLeft) => {
                if shift {
                    if self.sel_anchor.is_none() {
                        self.sel_anchor = Some(self.cursor);
                    }
                    self.cursor = if ctrl { self.word_left() } else { self.cursor.saturating_sub(1) };
                } else if let Some((a, _)) = self.selection() {
                    self.cursor = a;
                    self.sel_anchor = None;
                } else {
                    self.cursor = if ctrl { self.word_left() } else { self.cursor.saturating_sub(1) };
                }
                true
            }
            DecodedKey::RawKey(KeyCode::ArrowRight) => {
                if shift {
                    if self.sel_anchor.is_none() {
                        self.sel_anchor = Some(self.cursor);
                    }
                    self.cursor = if ctrl {
                        self.word_right()
                    } else {
                        (self.cursor + 1).min(self.buf.len())
                    };
                } else if let Some((_, b)) = self.selection() {
                    self.cursor = b;
                    self.sel_anchor = None;
                } else {
                    self.cursor = if ctrl {
                        self.word_right()
                    } else {
                        (self.cursor + 1).min(self.buf.len())
                    };
                }
                true
            }
            DecodedKey::RawKey(KeyCode::Home) => {
                if shift {
                    if self.sel_anchor.is_none() {
                        self.sel_anchor = Some(self.cursor);
                    }
                } else {
                    self.sel_anchor = None;
                }
                self.cursor = 0;
                true
            }
            DecodedKey::RawKey(KeyCode::End) => {
                if shift {
                    if self.sel_anchor.is_none() {
                        self.sel_anchor = Some(self.cursor);
                    }
                } else {
                    self.sel_anchor = None;
                }
                self.cursor = self.buf.len();
                true
            }
            DecodedKey::Unicode('\x08') => {
                if self.selection().is_some() {
                    self.push_undo();
                    self.delete_selection_no_undo();
                    return true;
                }
                if self.cursor > 0 {
                    self.push_undo();
                    self.cursor -= 1;
                    self.buf.remove(self.cursor);
                    return true;
                }
                false
            }
            DecodedKey::Unicode('\x7f') | DecodedKey::RawKey(KeyCode::Delete) => {
                if self.selection().is_some() {
                    self.push_undo();
                    self.delete_selection_no_undo();
                    return true;
                }
                if self.cursor < self.buf.len() {
                    self.push_undo();
                    self.buf.remove(self.cursor);
                    return true;
                }
                false
            }
            DecodedKey::Unicode(ch) if ch.is_ascii() && !ch.is_ascii_control() => {
                if self.buf.len() < self.max_len || self.selection().is_some() {
                    self.push_undo();
                    self.delete_selection_no_undo();
                    if self.buf.len() < self.max_len {
                        self.buf.insert(self.cursor, ch as u8);
                        self.cursor += 1;
                    }
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}

pub fn read_line_blocking() -> String {
    let mut kb = Keyboard::new(
        ScancodeSet1::new(),
        layouts::Us104Key,
        HandleControl::Ignore,
    );
    let start_col = crate::vga_buffer::current_col();
    let mut ed = LineEditor::new(140);
    let mut prev_len = 0usize;
    let mut hist_nav: Option<usize> = None;
    let mut last_tick = ticks();

    loop {
        x86_64::instructions::hlt();
        let now = ticks();
        if now != last_tick {
            last_tick = now;
            crate::sound::tick();
        }
        while let Some(scancode) = pop_scancode() {
            if let Ok(Some(ev)) = kb.add_byte(scancode) {
                if let Some(key) = decode_key_with_locale(&mut kb, ev) {
                    match key {
                        DecodedKey::Unicode('\n') => {
                            // Clear any selection highlight before committing line
                            if ed.selection().is_some() {
                                ed.sel_anchor = None;
                                crate::vga_buffer::redraw_input_selected(
                                    start_col,
                                    &ed.buf,
                                    ed.buf.len(),
                                    prev_len,
                                    None,
                                );
                            }
                            println!();
                            let out = String::from_utf8(ed.buf).unwrap_or_default();
                            let trimmed = out.trim();
                            if !trimmed.is_empty() {
                                let mut h = PROMPT_HISTORY.lock();
                                if h.last().map(|s| s.as_str()) != Some(trimmed) {
                                    h.push(trimmed.to_string());
                                    if h.len() > 64 {
                                        h.remove(0);
                                    }
                                }
                            }
                            return out;
                        }
                        DecodedKey::RawKey(KeyCode::ArrowUp) => {
                            let h = PROMPT_HISTORY.lock();
                            if !h.is_empty() {
                                let next = match hist_nav {
                                    None => 0,
                                    Some(n) => (n + 1).min(h.len() - 1),
                                };
                                hist_nav = Some(next);
                                let entry = h[h.len() - 1 - next].as_bytes();
                                ed.set_text(entry);
                                crate::vga_buffer::redraw_input_selected(
                                    start_col,
                                    &ed.buf,
                                    ed.cursor,
                                    prev_len,
                                    ed.selection(),
                                );
                                prev_len = ed.buf.len();
                            }
                        }
                        DecodedKey::RawKey(KeyCode::ArrowDown) => {
                            let h = PROMPT_HISTORY.lock();
                            if let Some(n) = hist_nav {
                                if n == 0 {
                                    hist_nav = None;
                                    ed.set_text(b"");
                                } else {
                                    let next = n - 1;
                                    hist_nav = Some(next);
                                    let entry = h[h.len() - 1 - next].as_bytes();
                                    ed.set_text(entry);
                                }
                                crate::vga_buffer::redraw_input_selected(
                                    start_col,
                                    &ed.buf,
                                    ed.cursor,
                                    prev_len,
                                    ed.selection(),
                                );
                                prev_len = ed.buf.len();
                            }
                        }
                        other => {
                            if ed.handle_edit_key(other) {
                                crate::vga_buffer::redraw_input_selected(
                                    start_col,
                                    &ed.buf,
                                    ed.cursor,
                                    prev_len,
                                    ed.selection(),
                                );
                                prev_len = ed.buf.len();
                            }
                        }
                    }
                }
            }
        }
    }
}

fn handle_global_media_action(action: u8) {
    match action {
        1 => {
            // Volume Down (-5%)
            let v = crate::ac97::adjust_volume(-5);
            let msg = alloc::format!("VOLUME  {}%", v);
            crate::fb::flash_media_osd(&msg, Some(v), v == 0);
        }
        2 => {
            // Volume Up (+5%)
            let v = crate::ac97::adjust_volume(5);
            let msg = alloc::format!("VOLUME  {}%", v);
            crate::fb::flash_media_osd(&msg, Some(v), false);
        }
        3 => {
            // Mute Toggle
            let (muted, v) = crate::ac97::toggle_mute();
            if muted {
                crate::fb::flash_media_osd("AUDIO  MUTED", Some(0), true);
            } else {
                let msg = alloc::format!("VOLUME  {}%", v);
                crate::fb::flash_media_osd(&msg, Some(v), false);
            }
        }
        4 => {
            // Play / Pause Toggle
            let paused = crate::ac97::toggle_pause();
            if paused {
                crate::fb::flash_media_osd("MEDIA  PAUSED", None, false);
            } else {
                crate::fb::flash_media_osd("MEDIA  PLAYING", None, false);
            }
        }
        5 => {
            // Media Stop
            crate::ac97::stop();
            crate::fb::flash_media_osd("MEDIA  STOPPED", None, true);
        }
        _ => {}
    }
}

pub fn process_keyboard_events() {
    static KEYBOARD: Lazy<Mutex<Keyboard<layouts::Us104Key, ScancodeSet1>>> = Lazy::new(|| {
        Mutex::new(Keyboard::new(
            ScancodeSet1::new(),
            layouts::Us104Key,
            HandleControl::Ignore,
        ))
    });
    static E0_PREFIX: AtomicBool = AtomicBool::new(false);

    while let Some(scancode) = pop_scancode() {
        // Intercept PS/2 Set 1 extended multimedia scancodes (0xE0 + code) globally!
        if E0_PREFIX.swap(false, Ordering::Relaxed) {
            let media_act = match scancode {
                0x2E => 1, // Volume Down
                0x30 => 2, // Volume Up
                0x20 => 3, // Mute
                0x22 => 4, // Play / Pause
                0x24 => 5, // Stop
                _ => 0,
            };
            if media_act != 0 {
                // Consume the extended code so pc-keyboard doesn't see a dangling E0
                let _ = KEYBOARD.lock().add_byte(scancode);
                handle_global_media_action(media_act);
                continue;
            }
            if matches!(scancode, 0xAE | 0xB0 | 0xA0 | 0xA2 | 0xA4) {
                let _ = KEYBOARD.lock().add_byte(scancode);
                continue;
            }
        } else if scancode == 0xE0 {
            E0_PREFIX.store(true, Ordering::Relaxed);
        }

        let mut keyboard = KEYBOARD.lock();
        if let Ok(Some(key_event)) = keyboard.add_byte(scancode) {
            // Global Ctrl+F7/F8/F9/F10 multimedia fallback hotkeys (works in QEMU & any keyboard!)
            if key_event.state == pc_keyboard::KeyState::Down && ctrl_held() {
                let fallback_act = match key_event.code {
                    KeyCode::F7 => 1,  // Vol -5%
                    KeyCode::F8 => 2,  // Vol +5%
                    KeyCode::F9 => 3,  // Mute toggle
                    KeyCode::F10 => 4, // Play / Pause toggle
                    _ => 0,
                };
                if fallback_act != 0 {
                    drop(keyboard);
                    handle_global_media_action(fallback_act);
                    continue;
                }
            }
            if crate::piano::is_active() {
                update_modifiers(&key_event);
                drop(keyboard);
                crate::piano::handle_event(key_event);
            } else if crate::raycast::is_active() {
                update_modifiers(&key_event);
                drop(keyboard);
                crate::raycast::handle_event(key_event);
            } else if crate::gb::is_active() {
                update_modifiers(&key_event);
                drop(keyboard);
                if key_event.state == pc_keyboard::KeyState::Down && key_event.code == KeyCode::F11 {
                    crate::perf_hud::toggle();
                } else if key_event.state == pc_keyboard::KeyState::Down
                    && matches!(key_event.code, KeyCode::F12 | KeyCode::PrintScreen)
                {
                    let fmt = if shift_held() {
                        crate::fb::ScreenshotFormat::Jpeg
                    } else {
                        crate::fb::screenshot_default_format()
                    };
                    if let Ok((path, w, h, sz)) = crate::fb::capture_screenshot(fmt, None) {
                        crate::sound::play_tone(1400, 35);
                        let badge = alloc::format!(
                            "SS saved: {} ({}x{}, {})",
                            path,
                            w,
                            h,
                            crate::shell::fmt_size(sz as u64)
                        );
                        crate::fb::flash_screenshot_badge(&badge);
                    }
                } else {
                    crate::gb::handle_event(key_event);
                }
            } else if let Some(key) = decode_key_with_locale(&mut keyboard, key_event) {
                drop(keyboard);
                if matches!(key, DecodedKey::RawKey(KeyCode::F11)) {
                    crate::perf_hud::toggle();
                    continue;
                }
                if matches!(key, DecodedKey::RawKey(KeyCode::F12) | DecodedKey::RawKey(KeyCode::PrintScreen)) {
                    let fmt = if shift_held() {
                        crate::fb::ScreenshotFormat::Jpeg
                    } else {
                        crate::fb::screenshot_default_format()
                    };
                    if let Ok((path, w, h, sz)) = crate::fb::capture_screenshot(fmt, None) {
                        crate::sound::play_tone(1400, 35);
                        let badge = alloc::format!(
                            "SS saved: {} ({}x{}, {})",
                            path,
                            w,
                            h,
                            crate::shell::fmt_size(sz as u64)
                        );
                        crate::fb::flash_screenshot_badge(&badge);
                    }
                    continue;
                }
                if crate::matrix::is_active() {
                    crate::matrix::handle_key(key);
                } else if crate::fire::is_active() {
                    crate::fire::handle_key(key);
                } else if crate::snake::is_active() {
                    crate::snake::handle_key(key);
                } else if crate::gfx_demo::is_active() {
                    crate::gfx_demo::handle_key(key);
                } else if crate::grapher::is_active() {
                    crate::grapher::handle_key(key);
                } else if crate::editor::is_active() {
                    crate::editor::handle_key(key);
                } else if crate::sheet::is_active() {
                    crate::sheet::handle_key(key);
                } else if crate::hex::is_active() {
                    crate::hex::handle_key(key);
                } else if crate::sand::is_active() {
                    crate::sand::handle_key(key);
                } else if crate::wm::is_active() {
                    crate::wm::handle_key(key);
                } else if crate::blackhole::is_active() {
                    crate::blackhole::handle_key(key);
                } else if crate::galaxy::is_active() {
                    crate::galaxy::handle_key(key);
                } else if crate::mandelbulb::is_active() {
                    crate::mandelbulb::handle_key(key);
                } else if crate::fluid::is_active() {
                    crate::fluid::handle_key(key);
                } else if crate::pathtrace::is_active() {
                    crate::pathtrace::handle_key(key);
                } else if crate::mandel::is_active() {
                    crate::mandel::handle_key(key);
                } else if crate::breakout::is_active() {
                    crate::breakout::handle_key(key);
                } else if crate::paint::is_active() {
                    crate::paint::handle_key(key);
                } else if crate::viewer::is_active() {
                    crate::viewer::handle_key(key);
                } else if crate::browser::is_active() {
                    crate::browser::handle_key(key);
                } else if crate::raster::is_active() {
                    crate::raster::handle_key(key);
                } else if crate::htop::is_active() {
                    crate::htop::handle_key(key);
                } else if crate::sortviz::is_active() {
                    crate::sortviz::handle_key(key);
                } else if crate::video::is_active() {
                    crate::video::handle_key(key);
                } else if crate::seigneurie::is_active() {
                    crate::seigneurie::handle_key(key);
                } else if crate::explorer::is_active() {
                    crate::explorer::handle_key(key);
                } else if crate::dirstat::is_active() {
                    crate::dirstat::handle_key(key);
                } else if crate::bytebeat::is_active() {
                    crate::bytebeat::handle_key(key);
                } else if crate::speak::is_active() {
                    crate::speak::handle_key(key);
                } else if crate::dither::is_active() {
                    crate::dither::handle_key(key);
                } else if crate::miner::is_active() {
                    crate::miner::handle_key(key);
                } else if crate::hasher::is_active() {
                    crate::hasher::handle_key(key);
                } else if crate::player::is_active() {
                    crate::player::handle_key(key);
                } else {
                    crate::shell::handle_key(key);
                }
            }
        }
    }
}

extern "x86-interrupt" fn keyboard_interrupt_handler(_stack_frame: InterruptStackFrame) {
    KBD_IRQS.fetch_add(1, Ordering::Relaxed);
    let mut port = Port::new(0x60);
    let scancode: u8 = unsafe { port.read() };
    push_scancode(scancode);

    unsafe {
        PICS.lock()
            .notify_end_of_interrupt(InterruptIndex::Keyboard.as_u8());
    }
}

extern "x86-interrupt" fn mouse_interrupt_handler(_stack_frame: InterruptStackFrame) {
    MOUSE_IRQS.fetch_add(1, Ordering::Relaxed);
    let mut port = Port::new(0x60);
    let byte: u8 = unsafe { port.read() };
    crate::mouse::handle_byte(byte);

    unsafe {
        PICS.lock()
            .notify_end_of_interrupt(InterruptIndex::Mouse.as_u8());
    }
}