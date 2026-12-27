use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::naked_asm;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_irq;

use crate::{allocator, fb, interrupts, ramfs, vga_buffer};

const STACK_SIZE: usize = 64 * 1024; // 64 KiB per kernel thread
const TIME_SLICE_TICKS: u8 = 2;      // 2 ticks @ 60 Hz (~33 ms quantum)

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct FxSave([u8; 512]);

impl FxSave {
    const fn zeroed() -> Self {
        Self([0u8; 512])
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThreadState {
    Running,
    Ready,
    Sleeping(u64),
    Finished,
}

impl ThreadState {
    pub fn as_str(self) -> &'static str {
        match self {
            ThreadState::Running => "RUN",
            ThreadState::Ready => "RDY",
            ThreadState::Sleeping(_) => "SLP",
            ThreadState::Finished => "END",
        }
    }
}

struct Thread {
    tid: u32,
    name: String,
    state: ThreadState,
    rsp: u64,
    _stack: Vec<u8>,
    stack_bytes: usize,
    fx: FxSave,
    entry: Option<Box<dyn FnOnce() + Send + 'static>>,
    cpu_ticks: u64,
    created_tick: u64,
    slice_left: u8,
}

struct Scheduler {
    threads: Vec<Box<Thread>>,
    current: usize,
    next_tid: u32,
    default_fx: FxSave,
    total_switches: u64,
}

impl Scheduler {
    const fn new() -> Self {
        Self {
            threads: Vec::new(),
            current: 0,
            next_tid: 1,
            default_fx: FxSave::zeroed(),
            total_switches: 0,
        }
    }
}

static SCHED: Mutex<Scheduler> = Mutex::new(Scheduler::new());
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static PREEMPT_DISABLE: AtomicUsize = AtomicUsize::new(0);

#[unsafe(naked)]
unsafe extern "C" fn switch_context(
    _old_rsp: *mut u64,
    _new_rsp: u64,
    _old_fx: *mut u8,
    _new_fx: *const u8,
) {
    naked_asm!(
        "fxsave64 [rdx]",
        "push rbx",
        "push rbp",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "pushfq",
        "mov [rdi], rsp",
        "mov rsp, rsi",
        "popfq",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbp",
        "pop rbx",
        "fxrstor64 [rcx]",
        "ret",
    );
}

extern "C" fn thread_trampoline() -> ! {
    // Enable interrupts in the newly started thread
    cpu_irq::enable();

    let entry = cpu_irq::without_interrupts(|| {
        let mut s = SCHED.lock();
        let cur = s.current;
        s.threads[cur].entry.take()
    });

    if let Some(func) = entry {
        func();
    }

    exit_current();
}

pub fn init() {
    cpu_irq::without_interrupts(|| {
        let mut s = SCHED.lock();
        if !s.threads.is_empty() {
            return;
        }
        // Capture clean FPU/SSE control state (FCW + MXCSR) for newly spawned threads
        let mut fx = FxSave::zeroed();
        unsafe {
            core::arch::asm!("fxsave64 [{}]", in(reg) fx.0.as_mut_ptr(), options(nostack));
        }
        s.default_fx = fx;

        // Register boot / main kernel thread as TID 0
        s.threads.push(Box::new(Thread {
            tid: 0,
            name: String::from("arns_main"),
            state: ThreadState::Running,
            rsp: 0,
            _stack: Vec::new(),
            stack_bytes: 0,
            fx,
            entry: None,
            cpu_ticks: 0,
            created_tick: interrupts::ticks(),
            slice_left: TIME_SLICE_TICKS,
        }));
        s.current = 0;
        s.next_tid = 1;
        INITIALIZED.store(true, Ordering::Release);
    });
}

#[allow(dead_code)]
#[inline]
pub fn preempt_disable() {
    PREEMPT_DISABLE.fetch_add(1, Ordering::Acquire);
}

#[allow(dead_code)]
#[inline]
pub fn preempt_enable() {
    PREEMPT_DISABLE.fetch_sub(1, Ordering::Release);
}

/// Lock-free check to ensure preemptive timer switch never deadlocks on kernel spinlocks.
#[inline]
pub fn can_preempt() -> bool {
    INITIALIZED.load(Ordering::Acquire)
        && PREEMPT_DISABLE.load(Ordering::Acquire) == 0
        && !crate::user::is_in_user_mode()
        && !SCHED.is_locked()
        && !allocator::is_locked()
        && !fb::is_locked()
        && !vga_buffer::is_locked()
        && !ramfs::is_locked()
}

/// Spawn a new preemptive kernel thread with its own 64 KiB stack.
pub fn spawn<F>(name: &str, func: F) -> u32
where
    F: FnOnce() + Send + 'static,
{
    cpu_irq::without_interrupts(|| {
        let mut s = SCHED.lock();
        let tid = s.next_tid;
        s.next_tid = s.next_tid.wrapping_add(1).max(1);

        let mut stack = vec![0u8; STACK_SIZE];
        let stack_top_raw = (stack.as_mut_ptr() as u64) + (STACK_SIZE as u64);
        // Align to 16 bytes, then offset by 8 so after `ret` into thread_trampoline, RSP % 16 == 8 (SysV ABI)
        let mut sp = (stack_top_raw & !0xFu64) - 8;

        let mut push_u64 = |val: u64| {
            sp -= 8;
            unsafe {
                *(sp as *mut u64) = val;
            }
        };

        // Initial stack frame matching switch_context's pop order:
        // ret -> thread_trampoline, rbx, rbp, r12, r13, r14, r15, rflags (IF=1)
        push_u64(thread_trampoline as *const () as u64);
        push_u64(0);     // rbx
        push_u64(0);     // rbp
        push_u64(0);     // r12
        push_u64(0);     // r13
        push_u64(0);     // r14
        push_u64(0);     // r15
        push_u64(0x202); // rflags: reserved bit 1 + IF (bit 9)

        let fx = s.default_fx;
        s.threads.push(Box::new(Thread {
            tid,
            name: String::from(name),
            state: ThreadState::Ready,
            rsp: sp,
            _stack: stack,
            stack_bytes: STACK_SIZE,
            fx,
            entry: Some(Box::new(func)),
            cpu_ticks: 0,
            created_tick: interrupts::ticks(),
            slice_left: TIME_SLICE_TICKS,
        }));

        tid
    })
}

/// Core round-robin scheduler switch. Must be called with interrupts disabled.
fn schedule_irqs_off() {
    let switch_args: Option<(*mut u64, u64, *mut u8, *const u8)> = {
        let mut s = SCHED.lock();
        if s.threads.len() <= 1 {
            return;
        }
        let now = interrupts::ticks();
        for t in s.threads.iter_mut() {
            if let ThreadState::Sleeping(wake) = t.state {
                if now >= wake {
                    t.state = ThreadState::Ready;
                }
            }
        }

        let cur = s.current;
        let len = s.threads.len();
        let mut next = None;
        for step in 1..=len {
            let idx = (cur + step) % len;
            if s.threads[idx].state == ThreadState::Ready {
                next = Some(idx);
                break;
            }
        }

        if let Some(next_idx) = next {
            if next_idx == cur {
                return;
            }
            if s.threads[cur].state == ThreadState::Running {
                s.threads[cur].state = ThreadState::Ready;
            }
            s.threads[next_idx].state = ThreadState::Running;
            s.threads[next_idx].slice_left = TIME_SLICE_TICKS;
            s.current = next_idx;
            s.total_switches += 1;

            let old_rsp_ptr: *mut u64 = &mut s.threads[cur].rsp;
            let new_rsp: u64 = s.threads[next_idx].rsp;
            let old_fx_ptr: *mut u8 = s.threads[cur].fx.0.as_mut_ptr();
            let new_fx_ptr: *const u8 = s.threads[next_idx].fx.0.as_ptr();
            Some((old_rsp_ptr, new_rsp, old_fx_ptr, new_fx_ptr))
        } else {
            None
        }
    };

    if let Some((old_rsp_ptr, new_rsp, old_fx_ptr, new_fx_ptr)) = switch_args {
        unsafe {
            switch_context(old_rsp_ptr, new_rsp, old_fx_ptr, new_fx_ptr);
        }
    }
}

/// Called from PIT Timer IRQ (60 Hz) AFTER sending EOI to the PIC.
pub fn on_timer_tick() {
    if !can_preempt() {
        return;
    }

    let should_switch = {
        let mut s = SCHED.lock();
        if s.threads.is_empty() {
            return;
        }
        let cur = s.current;
        s.threads[cur].cpu_ticks += 1;
        if s.threads.len() <= 1 {
            return;
        }
        if s.threads[cur].slice_left > 1 {
            s.threads[cur].slice_left -= 1;
            false
        } else {
            s.threads[cur].slice_left = 0;
            true
        }
    };

    if should_switch {
        schedule_irqs_off();
    }
}

/// Cooperatively yield the CPU to the next ready thread.
pub fn yield_now() {
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    cpu_irq::without_interrupts(|| {
        schedule_irqs_off();
    });
}

/// Sleep the current thread for `ticks` timer ticks (60 Hz).
pub fn sleep_ticks(ticks: u64) {
    if !INITIALIZED.load(Ordering::Acquire) || ticks == 0 {
        yield_now();
        return;
    }
    let wake = interrupts::ticks().wrapping_add(ticks);
    cpu_irq::without_interrupts(|| {
        {
            let mut s = SCHED.lock();
            let cur = s.current;
            if cur != 0 {
                s.threads[cur].state = ThreadState::Sleeping(wake);
            }
        }
        schedule_irqs_off();
    });
}

/// Mark current thread as finished and switch away permanently.
fn exit_current() -> ! {
    cpu_irq::disable();
    {
        let mut s = SCHED.lock();
        let cur = s.current;
        s.threads[cur].state = ThreadState::Finished;
    }
    loop {
        schedule_irqs_off();
        cpu_irq::enable_and_hlt();
        cpu_irq::disable();
    }
}

/// Terminate a spawned thread by TID (cannot kill TID 0 main kernel thread).
pub fn kill(tid: u32) -> Result<String, &'static str> {
    if tid == 0 {
        return Err("Cannot kill TID 0 (arns_main kernel thread).");
    }
    cpu_irq::without_interrupts(|| {
        let mut s = SCHED.lock();
        if let Some(t) = s.threads.iter_mut().find(|t| t.tid == tid) {
            if t.state == ThreadState::Finished {
                return Err("Thread already finished.");
            }
            t.state = ThreadState::Finished;
            Ok(t.name.clone())
        } else {
            Err("Thread ID not found.")
        }
    })
}

/// Free stacks of finished background threads (safe to call from main loop / TID 0).
pub fn reap_finished() {
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    cpu_irq::without_interrupts(|| {
        let mut s = SCHED.lock();
        if s.current != 0 {
            return;
        }
        let mut i = 1;
        while i < s.threads.len() {
            if s.threads[i].state == ThreadState::Finished {
                s.threads.remove(i);
            } else {
                i += 1;
            }
        }
    });
}

pub struct ThreadInfo {
    pub tid: u32,
    pub name: String,
    pub state: &'static str,
    pub cpu_ticks: u64,
    pub uptime_secs: u64,
    pub stack_kib: usize,
}

pub fn snapshot() -> (Vec<ThreadInfo>, u64) {
    cpu_irq::without_interrupts(|| {
        let s = SCHED.lock();
        let now = interrupts::ticks();
        let list = s
            .threads
            .iter()
            .map(|t| ThreadInfo {
                tid: t.tid,
                name: t.name.clone(),
                state: t.state.as_str(),
                cpu_ticks: t.cpu_ticks,
                uptime_secs: now.wrapping_sub(t.created_tick) / interrupts::TIMER_HZ,
                stack_kib: t.stack_bytes / 1024,
            })
            .collect();
        (list, s.total_switches)
    })
}
