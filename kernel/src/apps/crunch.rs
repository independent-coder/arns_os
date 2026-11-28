use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::x86_64::_rdtsc;
use core::fmt::Write as _;
use spin::Mutex;

use crate::vga_buffer::{self, Color};
use crate::{print, println};

const MAX_PI_DIGITS: usize = 500;
const PI_BUF_LEN: usize = (10 * MAX_PI_DIGITS) / 3 + 2;

const MAX_SIEVE: usize = 5_000_000;
const SIEVE_BYTES: usize = MAX_SIEVE / 8 + 1;

// Buffers en BSS pour garder la pile du noyau légère
static PI_BUF: Mutex<[u32; PI_BUF_LEN]> = Mutex::new([0; PI_BUF_LEN]);
static SIEVE_BUF: Mutex<[u8; SIEVE_BYTES]> = Mutex::new([0; SIEVE_BYTES]);

#[inline]
fn rdtsc() -> u64 {
    unsafe { _rdtsc() }
}

pub fn run(arg: &str) {
    let mut parts = arg.split_whitespace();
    let sub = parts.next().unwrap_or("");
    let val_str = parts.next().unwrap_or("");

    match sub {
        "pi" => {
            let digits = val_str.parse::<usize>().unwrap_or(100).clamp(1, MAX_PI_DIGITS);
            crunch_pi(digits);
        }
        "factor" => match val_str.parse::<u64>() {
            Ok(n) if n >= 2 => crunch_factor(n),
            _ => println!("Usage: crunch factor <n >= 2>"),
        },
        "primes" => {
            let limit = val_str.parse::<usize>().unwrap_or(100_000).clamp(2, MAX_SIEVE);
            crunch_primes(limit);
        }
        "fib" => match val_str.parse::<u32>() {
            Ok(n) if n <= 50_000 => crunch_fib(n),
            _ => println!("Usage: crunch fib <0..=50000>"),
        },
        "collatz" => match val_str.parse::<u64>() {
            Ok(n) if n >= 1 => crunch_collatz(n),
            _ => println!("Usage: crunch collatz <n >= 1>"),
        },
        _ => {
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            println!("Usage: crunch <mode> [n]");
            vga_buffer::clear_color();
            println!("  crunch pi [1..500]        - Compute digits of Pi (spigot)");
            println!("  crunch factor <u64>       - Prime factorization");
            println!("  crunch primes [2..5000000] - Sieve of Eratosthenes");
            println!("  crunch fib <0..50000>     - Arbitrary-precision Fibonacci (RAM BigInt)");
            println!("  crunch collatz <u64>      - 3n+1 steps & peak");
        }
    }
}

fn crunch_pi(digits: usize) {
    let len = (10 * digits) / 3 + 1;
    let mut out = [0u8; MAX_PI_DIGITS + 4];
    let mut out_len: usize = 0;

    let t0 = rdtsc();

    let mut a = PI_BUF.lock();
    for slot in a[..len].iter_mut() {
        *slot = 2;
    }

    let mut nines: usize = 0;
    let mut predigit: u32 = 0;
    let mut emitted: usize = 0;

    let mut emit = |d: u32| {
        if emitted == 0 {
            if out_len + 2 <= out.len() {
                out[out_len] = b'0' + d as u8;
                out[out_len + 1] = b'.';
                out_len += 2;
            }
        } else if out_len < out.len() {
            out[out_len] = b'0' + d as u8;
            out_len += 1;
        }
        emitted += 1;
    };

    for j in 1..=digits {
        let mut q: u32 = 0;
        for i in (1..=len).rev() {
            let idx = i - 1;
            let x = 10 * a[idx] + q * (i as u32);
            let denom = (2 * i - 1) as u32;
            a[idx] = x % denom;
            q = x / denom;
        }
        a[0] = q % 10;
        q /= 10;

        if q == 9 {
            nines += 1;
        } else if q == 10 {
            emit(predigit + 1);
            for _ in 0..nines {
                emit(0);
            }
            predigit = 0;
            nines = 0;
        } else {
            if j > 1 {
                emit(predigit);
            }
            predigit = q;
            for _ in 0..nines {
                emit(9);
            }
            nines = 0;
        }
    }
    emit(predigit);

    let cycles = rdtsc().wrapping_sub(t0);
    drop(a);

    if let Ok(s) = core::str::from_utf8(&out[..out_len]) {
        println!("{}", s);
    }
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} digits in {} cycles)", digits, cycles);
    vga_buffer::clear_color();
}
fn crunch_factor(orig: u64) {
    let t0 = rdtsc();
    let mut n = orig;
    let mut first = true;

    print!("{} = ", orig);

    let mut d: u64 = 2;
    while d <= n / d {
        if n % d == 0 {
            let mut exp = 0u32;
            while n % d == 0 {
                n /= d;
                exp += 1;
            }
            if !first {
                print!(" * ");
            }
            first = false;
            if exp > 1 {
                print!("{}^{}", d, exp);
            } else {
                print!("{}", d);
            }
        }
        d += if d == 2 { 1 } else { 2 };
    }

    if n > 1 {
        if !first {
            print!(" * ");
        }
        print!("{}", n);
    }

    let cycles = rdtsc().wrapping_sub(t0);
    println!();
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} cycles)", cycles);
    vga_buffer::clear_color();
}

fn crunch_primes(limit: usize) {
    let t0 = rdtsc();
    let mut bits = SIEVE_BUF.lock();
    let bytes_needed = limit / 8 + 1;
    bits[..bytes_needed].fill(0); // 0 = prime, 1 = composite

    let mut p = 2usize;
    while p * p <= limit {
        if (bits[p >> 3] & (1 << (p & 7))) == 0 {
            let mut m = p * p;
            while m <= limit {
                bits[m >> 3] |= 1 << (m & 7);
                m += p;
            }
        }
        p += 1;
    }

    let mut count = 0usize;
    let mut largest = 2usize;
    for n in 2..=limit {
        if (bits[n >> 3] & (1 << (n & 7))) == 0 {
            count += 1;
            largest = n;
        }
    }

    let cycles = rdtsc().wrapping_sub(t0);
    println!(
        "Primes <= {}: {} found (largest: {})",
        limit, count, largest
    );
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} cycles)", cycles);
    vga_buffer::clear_color();
}

const BIG_BASE: u64 = 1_000_000_000;

fn big_add_into(a: &[u32], b: &[u32], out: &mut Vec<u32>) {
    out.clear();
    let len = a.len().max(b.len());
    let mut carry: u64 = 0;
    for i in 0..len {
        let av = *a.get(i).unwrap_or(&0) as u64;
        let bv = *b.get(i).unwrap_or(&0) as u64;
        let sum = av + bv + carry;
        if sum >= BIG_BASE {
            out.push((sum - BIG_BASE) as u32);
            carry = 1;
        } else {
            out.push(sum as u32);
            carry = 0;
        }
    }
    if carry > 0 {
        out.push(carry as u32);
    }
}

fn big_to_string(limbs: &[u32]) -> String {
    if limbs.is_empty() {
        return String::from("0");
    }
    let mut s = String::with_capacity(limbs.len() * 9);
    let last = limbs.len() - 1;
    let _ = write!(s, "{}", limbs[last]);
    for &limb in limbs[..last].iter().rev() {
        let _ = write!(s, "{:09}", limb);
    }
    s
}

fn crunch_fib(n: u32) {
    if n <= 186 {
        let t0 = rdtsc();
        let val = if n == 0 {
            0u128
        } else {
            let mut a: u128 = 0;
            let mut b: u128 = 1;
            for _ in 1..n {
                let next = a + b;
                a = b;
                b = next;
            }
            b
        };
        let cycles = rdtsc().wrapping_sub(t0);
        println!("fib({}) = {}", n, val);
        vga_buffer::set_color(Color::DarkGray, Color::Black);
        println!("({} cycles, u128)", cycles);
        vga_buffer::clear_color();
        return;
    }

    let t0 = rdtsc();
    let mut a: Vec<u32> = vec![0];
    let mut b: Vec<u32> = vec![1];
    let mut next: Vec<u32> = Vec::with_capacity((n as usize) / 40 + 4);

    for _ in 1..n {
        big_add_into(&a, &b, &mut next);
        core::mem::swap(&mut a, &mut b);
        core::mem::swap(&mut b, &mut next);
    }
    let cycles = rdtsc().wrapping_sub(t0);
    let digits = big_to_string(&b);
    let len = digits.len();

    if len <= 600 {
        println!("fib({}) = {}", n, digits);
    } else {
        let preview = format!("{}...{}", &digits[..40], &digits[len - 40..]);
        println!("fib({}) = {} ({} digits)", n, preview, len);
        crate::ramfs::write("fib.txt", digits.as_bytes());
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        println!("Full result saved to 'fib.txt' (use 'cat fib.txt' or 'edit fib.txt')");
    }

    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} cycles, {} limbs in RAM)", cycles, b.len());
    vga_buffer::clear_color();
}

fn crunch_collatz(orig: u64) {
    let t0 = rdtsc();
    let mut n: u128 = orig as u128;
    let mut steps: u64 = 0;
    let mut peak: u128 = n;

    while n != 1 {
        if n & 1 == 0 {
            n >>= 1;
        } else {
            n = 3 * n + 1;
            if n > peak {
                peak = n;
            }
        }
        steps += 1;
    }

    let cycles = rdtsc().wrapping_sub(t0);
    println!("collatz({}): {} steps, peak = {}", orig, steps, peak);
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} cycles)", cycles);
    vga_buffer::clear_color();
}