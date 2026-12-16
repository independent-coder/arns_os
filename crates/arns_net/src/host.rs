use spin::RwLock;

/// Console color hint for `NetHostFns::print_line`.
pub const COLOR_DEFAULT: u8 = 0;
pub const COLOR_YELLOW: u8 = 1;
pub const COLOR_GREEN: u8 = 2;

/// Host callbacks injected by the kernel once at boot.
#[derive(Clone, Copy)]
pub struct NetHostFns {
    pub ticks: fn() -> u64,
    pub timer_hz: u64,
    pub hlt: fn(),
    pub print_line: fn(color: u8, msg: &str),
    pub save_file: fn(path: &str, data: &[u8]),
}

fn default_ticks() -> u64 {
    0
}
fn default_hlt() {
    core::hint::spin_loop();
}
fn default_print_line(_color: u8, _msg: &str) {}
fn default_save_file(_path: &str, _data: &[u8]) {}

static HOST: RwLock<NetHostFns> = RwLock::new(NetHostFns {
    ticks: default_ticks,
    timer_hz: 60,
    hlt: default_hlt,
    print_line: default_print_line,
    save_file: default_save_file,
});

pub fn init_host(fns: NetHostFns) {
    *HOST.write() = fns;
}

#[inline]
pub fn ticks() -> u64 {
    (HOST.read().ticks)()
}

#[inline]
pub fn timer_hz() -> u64 {
    HOST.read().timer_hz.max(1)
}

#[inline]
pub fn hlt() {
    (HOST.read().hlt)();
}

#[inline]
pub fn log(msg: &str) {
    (HOST.read().print_line)(COLOR_DEFAULT, msg);
}

#[inline]
pub fn log_yellow(msg: &str) {
    (HOST.read().print_line)(COLOR_YELLOW, msg);
}

#[inline]
pub fn log_green(msg: &str) {
    (HOST.read().print_line)(COLOR_GREEN, msg);
}

#[inline]
pub fn save_file(path: &str, data: &[u8]) {
    (HOST.read().save_file)(path, data);
}
