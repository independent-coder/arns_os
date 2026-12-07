use alloc::string::String;
use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use pc_keyboard::{HandleControl, Keyboard, ScancodeSet1, layouts};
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
}

pub fn cpu_load_permille() -> u64 {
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
    idt
});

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
    push_scancode(scancode);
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

pub fn read_line_blocking() -> String {
    let mut kb = Keyboard::new(
        ScancodeSet1::new(),
        layouts::Us104Key,
        HandleControl::Ignore,
    );
    let mut line = String::new();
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
                if let Some(pc_keyboard::DecodedKey::Unicode(c)) = kb.process_keyevent(ev) {
                    match c {
                        '\n' => {
                            println!();
                            return line;
                        }
                        '\x08' => {
                            if !line.is_empty() {
                                line.pop();
                                crate::print!("\x08");
                            }
                        }
                        ch if ch.is_ascii() && !ch.is_ascii_control() => {
                            line.push(ch);
                            crate::print!("{}", ch);
                        }
                        _ => {}
                    }
                }
            }
        }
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

    while let Some(scancode) = pop_scancode() {
        let mut keyboard = KEYBOARD.lock();
        if let Ok(Some(key_event)) = keyboard.add_byte(scancode) {
            if crate::piano::is_active() {
                drop(keyboard);
                crate::piano::handle_event(key_event);
            } else if crate::raycast::is_active() {
                drop(keyboard);
                crate::raycast::handle_event(key_event);
            } else if let Some(key) = keyboard.process_keyevent(key_event) {
                drop(keyboard);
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