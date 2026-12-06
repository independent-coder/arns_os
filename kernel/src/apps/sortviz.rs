use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::{ac97, fat32, fb, interrupts, ramfs, sound, viewer};

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Algo {
    Quick,
    Merge,
    Heap,
    Shell,
    Insertion,
    Cocktail,
    SmpMerge,
}

impl Algo {
    fn name(self) -> &'static str {
        match self {
            Algo::Quick => "QuickSort",
            Algo::Merge => "MergeSort",
            Algo::Heap => "HeapSort",
            Algo::Shell => "ShellSort",
            Algo::Insertion => "InsertionSort",
            Algo::Cocktail => "CocktailShaker",
            Algo::SmpMerge => "SMP-MergeSort",
        }
    }

    fn next(self) -> Self {
        match self {
            Algo::Quick => Algo::Merge,
            Algo::Merge => Algo::Heap,
            Algo::Heap => Algo::Shell,
            Algo::Shell => Algo::Insertion,
            Algo::Insertion => Algo::Cocktail,
            Algo::Cocktail => Algo::SmpMerge,
            Algo::SmpMerge => Algo::Quick,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VizMode {
    Bars,
    ImageSlices,
    PixelRows,
}

impl VizMode {
    fn label(self) -> &'static str {
        match self {
            VizMode::Bars => "Numbers (Bars)",
            VizMode::ImageSlices => "Image Slices",
            VizMode::PixelRows => "Image Pixel-Sort",
        }
    }
}

struct ImageData {
    name: String,
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}

/// Recorded atomic step for clean, resumable, frame-paced visualization of any algorithm.
#[derive(Clone, Copy)]
enum StepOp {
    Compare(usize, usize),
    Swap(usize, usize),
    Write(usize, u32),
}

enum LiveStepper {
    Tape,
    Insertion { i: usize, j: usize },
    Cocktail { start: usize, end: usize, i: usize, forward: bool, swapped: bool },
}

struct SortState {
    algo: Algo,
    mode: VizMode,
    // Current array being visualized (in Bars & ImageSlices, values are 0..n representing original indices)
    arr: Vec<u32>,
    n: usize,
    // Pre-recorded step tape for O(N log N) algos; live zero-RAM stepper for O(N^2) algos
    ops: Vec<StepOp>,
    op_idx: usize,
    stepper: LiveStepper,
    // Pixel-row sort state (for PixelRows mode: sorts row-by-row by luminance)
    pix_rgb: Vec<u8>,
    pix_row: usize,
    // Visual highlights
    hi_a: Option<usize>,
    hi_b: Option<usize>,
    hi_is_swap: bool,
    verify_idx: Option<usize>,
    // Counters & pure CPU benchmark cycles (independent of visualization speed!)
    comparisons: u64,
    writes: u64,
    sort_cycles: u64,
    // Controls
    speed: usize, // ops per frame
    paused: bool,
    done: bool,
    sound_on: bool,
    last_freq: u32,
    rng: u64,
    img: Option<ImageData>,
    dirty: bool,
}

static STATE: Mutex<Option<SortState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn next_rand(rng: &mut u64) -> u64 {
    *rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    *rng >> 16
}

fn hsv_to_rgb(h_deg: u32) -> (u8, u8, u8) {
    let h = h_deg % 360;
    let sector = h / 60;
    let frac = ((h % 60) * 255) / 60;
    let up = frac as u8;
    let dn = (255 - frac) as u8;
    match sector {
        0 => (255, up, 40),
        1 => (dn, 255, 40),
        2 => (40, 255, up),
        3 => (40, dn, 255),
        4 => (up, 40, 255),
        _ => (255, 40, dn),
    }
}

/// Generate a vibrant built-in plasma gradient image if user switches to Image mode without loading a file.
fn make_builtin_gradient() -> ImageData {
    let w = 256usize;
    let h = 160usize;
    let mut rgb = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let hue = ((x * 360) / w + (y * 90) / h) as u32;
            let (r, g, b) = hsv_to_rgb(hue);
            let shade = 140 + ((y * 115) / h) as u16;
            let off = (y * w + x) * 3;
            rgb[off] = ((r as u16 * shade) / 255) as u8;
            rgb[off + 1] = ((g as u16 * shade) / 255) as u8;
            rgb[off + 2] = ((b as u16 * shade) / 255) as u8;
        }
    }
    ImageData {
        name: String::from("Rainbow Gradient"),
        w,
        h,
        rgb,
    }
}

// --- Step-recording sort implementations (generate exact sequence of Compare / Swap / Write ops) ---

fn record_sort(algo: Algo, initial: &[u32]) -> Vec<StepOp> {
    let mut a = initial.to_vec();
    let mut ops = Vec::with_capacity((a.len() * 12).min(262_144));
    match algo {
        Algo::Quick => rec_quicksort(&mut a, &mut ops),
        Algo::Merge => rec_mergesort(&mut a, &mut ops),
        Algo::Heap => rec_heapsort(&mut a, &mut ops),
        Algo::Shell => rec_shellsort(&mut a, &mut ops),
        Algo::Insertion => rec_insertion(&mut a, &mut ops),
        Algo::Cocktail => rec_cocktail(&mut a, &mut ops),
        Algo::SmpMerge => rec_smp_mergesort(&mut a, &mut ops),
    }
    ops
}

fn rec_quicksort(a: &mut [u32], ops: &mut Vec<StepOp>) {
    if a.len() <= 1 {
        return;
    }
    let mut stack = Vec::new();
    stack.push((0usize, a.len() - 1));
    while let Some((lo, hi)) = stack.pop() {
        if lo >= hi {
            continue;
        }
        let pivot = a[hi];
        let mut i = lo;
        for j in lo..hi {
            ops.push(StepOp::Compare(j, hi));
            if a[j] <= pivot {
                if i != j {
                    a.swap(i, j);
                    ops.push(StepOp::Swap(i, j));
                }
                i += 1;
            }
        }
        if i != hi {
            a.swap(i, hi);
            ops.push(StepOp::Swap(i, hi));
        }
        if i > lo + 1 {
            stack.push((lo, i - 1));
        }
        if i + 1 < hi {
            stack.push((i + 1, hi));
        }
    }
}

fn rec_mergesort_range(a: &mut [u32], base_off: usize, ops: &mut Vec<StepOp>) {
    let n = a.len();
    if n <= 1 {
        return;
    }
    let mut buf = vec![0u32; n];
    let mut width = 1usize;
    while width < n {
        let mut left = 0usize;
        while left < n {
            let mid = (left + width).min(n);
            let right = (left + width * 2).min(n);
            let mut i = left;
            let mut j = mid;
            let mut k = left;
            while i < mid && j < right {
                ops.push(StepOp::Compare(base_off + i, base_off + j));
                if a[i] <= a[j] {
                    buf[k] = a[i];
                    i += 1;
                } else {
                    buf[k] = a[j];
                    j += 1;
                }
                k += 1;
            }
            while i < mid {
                buf[k] = a[i];
                i += 1;
                k += 1;
            }
            while j < right {
                buf[k] = a[j];
                j += 1;
                k += 1;
            }
            for idx in left..right {
                a[idx] = buf[idx];
                ops.push(StepOp::Write(base_off + idx, buf[idx]));
            }
            left += width * 2;
        }
        width *= 2;
    }
}

/// True multi-core SMP Parallel MergeSort: partitions the array across all online CPU cores,
/// sorts each partition in parallel via `smp::parallel_for`, interleaves ops for simultaneous
/// multi-core visualization, and finishes with pairwise merges.
fn rec_smp_mergesort(a: &mut [u32], ops: &mut Vec<StepOp>) {
    let n = a.len();
    let k = crate::smp::online_cpus().clamp(1, 8);
    if k <= 1 || n < k * 4 {
        rec_mergesort(a, ops);
        return;
    }

    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(k);
    for c in 0..k {
        let s = (c * n) / k;
        let e = ((c + 1) * n) / k;
        ranges.push((s, e));
    }

    let mut per_core_ops: Vec<Vec<StepOp>> = (0..k).map(|_| Vec::new()).collect();
    let arr_ptr = a.as_mut_ptr() as usize;
    let ops_ptr = per_core_ops.as_mut_ptr() as usize;

    crate::smp::parallel_for(k, |c0, c1| {
        for c in c0..c1 {
            let (s, e) = ranges[c];
            let slice = unsafe { core::slice::from_raw_parts_mut((arr_ptr as *mut u32).add(s), e - s) };
            let local_ops = unsafe { &mut *(ops_ptr as *mut Vec<StepOp>).add(c) };
            rec_mergesort_range(slice, s, local_ops);
        }
    });

    // Interleave all K cores' ops round-robin so you see all cores sorting simultaneously!
    let max_len = per_core_ops.iter().map(|v| v.len()).max().unwrap_or(0);
    ops.reserve(per_core_ops.iter().map(|v| v.len()).sum::<usize>() + n * 4);
    for step in 0..max_len {
        for core_ops in &per_core_ops {
            if step < core_ops.len() {
                ops.push(core_ops[step]);
            }
        }
    }

    // Final merge of the K sorted partitions
    let mut buf = vec![0u32; n];
    let mut cur_ranges = ranges;
    while cur_ranges.len() > 1 {
        let mut next_ranges = Vec::new();
        let mut idx = 0usize;
        while idx < cur_ranges.len() {
            if idx + 1 < cur_ranges.len() {
                let (l0, r0) = cur_ranges[idx];
                let (l1, r1) = cur_ranges[idx + 1];
                let mut i = l0;
                let mut j = l1;
                let mut out = l0;
                while i < r0 && j < r1 {
                    ops.push(StepOp::Compare(i, j));
                    if a[i] <= a[j] {
                        buf[out] = a[i];
                        i += 1;
                    } else {
                        buf[out] = a[j];
                        j += 1;
                    }
                    out += 1;
                }
                while i < r0 {
                    buf[out] = a[i];
                    i += 1;
                    out += 1;
                }
                while j < r1 {
                    buf[out] = a[j];
                    j += 1;
                    out += 1;
                }
                for p in l0..r1 {
                    a[p] = buf[p];
                    ops.push(StepOp::Write(p, buf[p]));
                }
                next_ranges.push((l0, r1));
                idx += 2;
            } else {
                next_ranges.push(cur_ranges[idx]);
                idx += 1;
            }
        }
        cur_ranges = next_ranges;
    }
}

fn rec_mergesort(a: &mut [u32], ops: &mut Vec<StepOp>) {
    let n = a.len();
    let mut buf = vec![0u32; n];
    let mut width = 1usize;
    while width < n {
        let mut left = 0usize;
        while left < n {
            let mid = (left + width).min(n);
            let right = (left + width * 2).min(n);
            let mut i = left;
            let mut j = mid;
            let mut k = left;
            while i < mid && j < right {
                ops.push(StepOp::Compare(i, j));
                if a[i] <= a[j] {
                    buf[k] = a[i];
                    i += 1;
                } else {
                    buf[k] = a[j];
                    j += 1;
                }
                k += 1;
            }
            while i < mid {
                buf[k] = a[i];
                i += 1;
                k += 1;
            }
            while j < right {
                buf[k] = a[j];
                j += 1;
                k += 1;
            }
            for idx in left..right {
                a[idx] = buf[idx];
                ops.push(StepOp::Write(idx, buf[idx]));
            }
            left += width * 2;
        }
        width *= 2;
    }
}

fn rec_heapsort(a: &mut [u32], ops: &mut Vec<StepOp>) {
    let n = a.len();
    if n <= 1 {
        return;
    }
    let sift_down = |a: &mut [u32], ops: &mut Vec<StepOp>, mut root: usize, end: usize| {
        loop {
            let left = root * 2 + 1;
            if left >= end {
                break;
            }
            let mut swap_idx = root;
            ops.push(StepOp::Compare(swap_idx, left));
            if a[swap_idx] < a[left] {
                swap_idx = left;
            }
            let right = left + 1;
            if right < end {
                ops.push(StepOp::Compare(swap_idx, right));
                if a[swap_idx] < a[right] {
                    swap_idx = right;
                }
            }
            if swap_idx == root {
                break;
            }
            a.swap(root, swap_idx);
            ops.push(StepOp::Swap(root, swap_idx));
            root = swap_idx;
        }
    };

    for start in (0..n / 2).rev() {
        sift_down(a, ops, start, n);
    }
    for end in (1..n).rev() {
        a.swap(0, end);
        ops.push(StepOp::Swap(0, end));
        sift_down(a, ops, 0, end);
    }
}

fn rec_shellsort(a: &mut [u32], ops: &mut Vec<StepOp>) {
    let n = a.len();
    let gaps = [16384usize, 7001, 3013, 1750, 701, 301, 132, 57, 23, 10, 4, 1];
    for &gap in &gaps {
        if gap >= n {
            continue;
        }
        for i in gap..n {
            let temp = a[i];
            let mut j = i;
            while j >= gap {
                ops.push(StepOp::Compare(j - gap, j));
                if a[j - gap] > temp {
                    a[j] = a[j - gap];
                    ops.push(StepOp::Write(j, a[j]));
                    j -= gap;
                } else {
                    break;
                }
            }
            a[j] = temp;
            ops.push(StepOp::Write(j, temp));
        }
    }
}

fn rec_insertion(a: &mut [u32], ops: &mut Vec<StepOp>) {
    const MAX_OPS: usize = 1_500_000;
    for i in 1..a.len() {
        let mut j = i;
        while j > 0 {
            if ops.len() >= MAX_OPS {
                return;
            }
            ops.push(StepOp::Compare(j - 1, j));
            if a[j - 1] > a[j] {
                a.swap(j - 1, j);
                ops.push(StepOp::Swap(j - 1, j));
                j -= 1;
            } else {
                break;
            }
        }
    }
}

fn rec_cocktail(a: &mut [u32], ops: &mut Vec<StepOp>) {
    const MAX_OPS: usize = 1_500_000;
    if a.len() <= 1 {
        return;
    }
    let mut start = 0usize;
    let mut end = a.len() - 1;
    let mut swapped = true;
    while swapped && start < end {
        swapped = false;
        for i in start..end {
            if ops.len() >= MAX_OPS {
                return;
            }
            ops.push(StepOp::Compare(i, i + 1));
            if a[i] > a[i + 1] {
                a.swap(i, i + 1);
                ops.push(StepOp::Swap(i, i + 1));
                swapped = true;
            }
        }
        if !swapped {
            break;
        }
        swapped = false;
        end = end.saturating_sub(1);
        for i in (start..end).rev() {
            if ops.len() >= MAX_OPS {
                return;
            }
            ops.push(StepOp::Compare(i, i + 1));
            if a[i] > a[i + 1] {
                a.swap(i, i + 1);
                ops.push(StepOp::Swap(i, i + 1));
                swapped = true;
            }
        }
        start += 1;
    }
}

fn stop_audio() {
    if ac97::is_present() {
        ac97::stop();
    } else {
        sound::stop_tone();
    }
}

fn play_audio_freq(freq: u32) {
    if sound::is_muted() {
        return;
    }
    if ac97::is_present() {
        // Pure smooth 16-bit 48kHz stereo sine wave (waveform 0)
        ac97::start_synth_note(freq, 0);
    } else {
        sound::play_tone(freq, 22);
    }
}

fn reset_and_shuffle(st: &mut SortState) {
    st.sort_cycles = 0;
    st.last_freq = 0;
    if st.mode == VizMode::PixelRows {
        if st.img.is_none() {
            st.img = Some(make_builtin_gradient());
        }
        if let Some(ref img) = st.img {
            st.pix_rgb.clear();
            let (_, free, _) = crate::allocator::stats();
            if img.rgb.len() + 16 * 1024 * 1024 < free {
                st.pix_rgb = img.rgb.clone();
            }
            st.pix_row = 0;
        }
        st.comparisons = 0;
        st.writes = 0;
        st.hi_a = None;
        st.hi_b = None;
        st.verify_idx = None;
        st.done = false;
        st.dirty = true;
        return;
    }

    st.pix_rgb.clear();
    let n = if st.mode == VizMode::ImageSlices {
        if st.img.is_none() {
            st.img = Some(make_builtin_gradient());
        }
        st.img.as_ref().map(|i| i.w).unwrap_or(st.n)
    } else {
        st.n
    };

    let mut arr: Vec<u32> = (0..n as u32).collect();
    // Fisher-Yates shuffle
    for i in (1..n).rev() {
        let j = (next_rand(&mut st.rng) as usize) % (i + 1);
        arr.swap(i, j);
    }

    st.ops.clear();
    match st.algo {
        Algo::Insertion => {
            st.stepper = LiveStepper::Insertion { i: 1, j: 1 };
        }
        Algo::Cocktail => {
            st.stepper = LiveStepper::Cocktail {
                start: 0,
                end: n.saturating_sub(1),
                i: 0,
                forward: true,
                swapped: false,
            };
        }
        _ => {
            let t0 = unsafe { core::arch::x86_64::_rdtsc() };
            st.ops = record_sort(st.algo, &arr);
            let t1 = unsafe { core::arch::x86_64::_rdtsc() };
            st.sort_cycles = t1.wrapping_sub(t0);
            st.stepper = LiveStepper::Tape;
        }
    }
    st.arr = arr;
    st.op_idx = 0;
    st.comparisons = 0;
    st.writes = 0;
    st.hi_a = None;
    st.hi_b = None;
    st.hi_is_swap = false;
    st.verify_idx = None;
    st.done = false;
    st.dirty = true;
}

pub fn start(arg: &str, no_limit: bool) {
    start_internal(arg, None, no_limit);
}

pub fn start_in_fat32(display_name: &str, fat_path: &str, no_limit: bool) {
    start_internal(display_name, Some(fat_path), no_limit);
}

fn start_internal(arg: &str, fat_path: Option<&str>, no_limit: bool) {
    let trimmed = arg.trim();
    let mut img_opt: Option<ImageData> = None;
    let mut mode = VizMode::Bars;

    if !trimmed.is_empty() {
        let data_opt = if let Some(fp) = fat_path {
            fat32::read_file(fp).ok()
        } else {
            ramfs::read(trimmed)
        };
        if let Some(bytes) = data_opt {
            match viewer::decode_full(&bytes, no_limit) {
                Ok((w, h, _, rgb)) => {
                    img_opt = Some(ImageData {
                        name: trimmed.to_string(),
                        w,
                        h,
                        rgb,
                    });
                    mode = VizMode::ImageSlices;
                }
                Err(e) => {
                    crate::println!("ArnsSortViz error: {}", e);
                    return;
                }
            }
        } else {
            crate::println!("File not found: '{}'", trimmed);
            return;
        }
    }

    let seed = interrupts::ticks().wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_1234_5678_9ABC;
    let init_speed = match img_opt.as_ref() {
        Some(i) if i.w >= 2000 => 256,
        Some(i) if i.w >= 800 => 64,
        _ => 16,
    };
    let mut st = SortState {
        algo: Algo::Quick,
        mode,
        arr: Vec::new(),
        n: 160,
        ops: Vec::new(),
        op_idx: 0,
        stepper: LiveStepper::Tape,
        pix_rgb: Vec::new(),
        pix_row: 0,
        hi_a: None,
        hi_b: None,
        hi_is_swap: false,
        verify_idx: None,
        comparisons: 0,
        writes: 0,
        sort_cycles: 0,
        speed: init_speed,
        paused: false,
        done: false,
        sound_on: true,
        last_freq: 0,
        rng: seed,
        img: img_opt,
        dirty: true,
    };
    reset_and_shuffle(&mut st);

    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

pub fn handle_key(key: DecodedKey) {
    match key {
        DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('\x1b')
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            stop_audio();
            ACTIVE.store(false, Ordering::Relaxed);
            *STATE.lock() = None;
        }
        DecodedKey::Unicode(' ') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.paused = !st.paused;
                if st.paused {
                    stop_audio();
                }
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            if let Some(st) = STATE.lock().as_mut() {
                reset_and_shuffle(st);
            }
        }
        DecodedKey::Unicode('\t') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.algo = st.algo.next();
                reset_and_shuffle(st);
            }
        }
        DecodedKey::Unicode('1') => set_algo(Algo::Quick),
        DecodedKey::Unicode('2') => set_algo(Algo::Merge),
        DecodedKey::Unicode('3') => set_algo(Algo::Heap),
        DecodedKey::Unicode('4') => set_algo(Algo::Shell),
        DecodedKey::Unicode('5') => set_algo(Algo::Insertion),
        DecodedKey::Unicode('6') => set_algo(Algo::Cocktail),
        DecodedKey::Unicode('7') => set_algo(Algo::SmpMerge),
        DecodedKey::Unicode('m') | DecodedKey::Unicode('M') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.mode = match st.mode {
                    VizMode::Bars => VizMode::ImageSlices,
                    VizMode::ImageSlices => VizMode::PixelRows,
                    VizMode::PixelRows => VizMode::Bars,
                };
                reset_and_shuffle(st);
            }
        }
        DecodedKey::Unicode('n') | DecodedKey::Unicode('N') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.n = match st.n {
                    64 => 128,
                    128 => 160,
                    160 => 256,
                    256 => 384,
                    _ => 64,
                };
                if st.mode == VizMode::Bars {
                    reset_and_shuffle(st);
                }
            }
        }
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') | DecodedKey::RawKey(KeyCode::ArrowUp) => {
            if let Some(st) = STATE.lock().as_mut() {
                st.speed = (st.speed * 2).min(65536);
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('_') | DecodedKey::RawKey(KeyCode::ArrowDown) => {
            if let Some(st) = STATE.lock().as_mut() {
                st.speed = (st.speed / 2).max(1);
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('a') | DecodedKey::Unicode('A') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.sound_on = !st.sound_on;
                if !st.sound_on {
                    stop_audio();
                }
                st.dirty = true;
            }
        }
        _ => {}
    }
}

fn set_algo(algo: Algo) {
    if let Some(st) = STATE.lock().as_mut() {
        st.algo = algo;
        reset_and_shuffle(st);
    }
}

pub fn update() {
    if !is_active() {
        return;
    }

    let mut tone_freq: Option<u32> = None;
    let mut should_stop_audio = false;
    let mut should_render = false;

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        if !st.paused {
            if st.mode == VizMode::PixelRows {
                if !st.done {
                    if let Some(ref mut img) = st.img {
                        let w = img.w;
                        let h = img.h;
                        let target_buf: &mut Vec<u8> = if st.pix_rgb.is_empty() {
                            &mut img.rgb
                        } else {
                            &mut st.pix_rgb
                        };
                        let rows_per_frame = (st.speed / 2).clamp(1, 128);
                        let t0 = unsafe { core::arch::x86_64::_rdtsc() };
                        for _ in 0..rows_per_frame {
                            if st.pix_row >= h {
                                st.done = true;
                                should_stop_audio = true;
                                break;
                            }
                            let row_off = st.pix_row * w * 3;
                            let mut row_px: Vec<(u32, u8, u8, u8)> = Vec::with_capacity(w);
                            for x in 0..w {
                                let p = row_off + x * 3;
                                let r = target_buf[p];
                                let g = target_buf[p + 1];
                                let b = target_buf[p + 2];
                                // Perceptual luminance
                                let luma = (r as u32) * 299 + (g as u32) * 587 + (b as u32) * 114;
                                row_px.push((luma, r, g, b));
                            }
                            row_px.sort_unstable_by_key(|t| t.0);
                            for (x, &(_, r, g, b)) in row_px.iter().enumerate() {
                                let p = row_off + x * 3;
                                target_buf[p] = r;
                                target_buf[p + 1] = g;
                                target_buf[p + 2] = b;
                            }
                            st.comparisons += (w as u64) * 10;
                            st.writes += w as u64;
                            st.pix_row += 1;
                            if st.sound_on {
                                tone_freq = Some(220 + ((st.pix_row as u32 * 660) / h.max(1) as u32));
                            }
                        }
                        let t1 = unsafe { core::arch::x86_64::_rdtsc() };
                        st.sort_cycles = st.sort_cycles.saturating_add(t1.wrapping_sub(t0));
                        should_render = true;
                    }
                }
            } else if !st.done {
                let mut last_val = None;
                let n = st.arr.len();
                let is_live = !matches!(st.stepper, LiveStepper::Tape);
                let t0 = unsafe { core::arch::x86_64::_rdtsc() };
                for _ in 0..st.speed {
                    match &mut st.stepper {
                        LiveStepper::Tape => {
                            if st.op_idx >= st.ops.len() {
                                st.done = true;
                                st.hi_a = None;
                                st.hi_b = None;
                                st.verify_idx = Some(0);
                                break;
                            }
                            let op = st.ops[st.op_idx];
                            st.op_idx += 1;
                            match op {
                                StepOp::Compare(a, b) => {
                                    st.comparisons += 1;
                                    st.hi_a = Some(a);
                                    st.hi_b = Some(b);
                                    st.hi_is_swap = false;
                                    if a < n {
                                        last_val = Some(st.arr[a]);
                                    }
                                }
                                StepOp::Swap(a, b) => {
                                    if a < n && b < n {
                                        st.arr.swap(a, b);
                                        last_val = Some(st.arr[b]);
                                    }
                                    st.writes += 2;
                                    st.hi_a = Some(a);
                                    st.hi_b = Some(b);
                                    st.hi_is_swap = true;
                                }
                                StepOp::Write(idx, val) => {
                                    if idx < n {
                                        st.arr[idx] = val;
                                        last_val = Some(val);
                                    }
                                    st.writes += 1;
                                    st.hi_a = Some(idx);
                                    st.hi_b = None;
                                    st.hi_is_swap = true;
                                }
                            }
                        }
                        LiveStepper::Insertion { i, j } => {
                            if *i >= n {
                                st.done = true;
                                st.hi_a = None;
                                st.hi_b = None;
                                st.verify_idx = Some(0);
                                break;
                            }
                            if *j > 0 {
                                st.comparisons += 1;
                                st.hi_a = Some(*j - 1);
                                st.hi_b = Some(*j);
                                if st.arr[*j - 1] > st.arr[*j] {
                                    st.arr.swap(*j - 1, *j);
                                    st.writes += 2;
                                    st.hi_is_swap = true;
                                    last_val = Some(st.arr[*j - 1]);
                                    *j -= 1;
                                } else {
                                    st.hi_is_swap = false;
                                    last_val = Some(st.arr[*j]);
                                    *i += 1;
                                    *j = *i;
                                }
                            } else {
                                *i += 1;
                                *j = *i;
                            }
                        }
                        LiveStepper::Cocktail { start, end, i, forward, swapped } => {
                            if *start >= *end || n <= 1 {
                                st.done = true;
                                st.hi_a = None;
                                st.hi_b = None;
                                st.verify_idx = Some(0);
                                break;
                            }
                            if *forward {
                                st.comparisons += 1;
                                st.hi_a = Some(*i);
                                st.hi_b = Some(*i + 1);
                                if st.arr[*i] > st.arr[*i + 1] {
                                    st.arr.swap(*i, *i + 1);
                                    st.writes += 2;
                                    st.hi_is_swap = true;
                                    *swapped = true;
                                } else {
                                    st.hi_is_swap = false;
                                }
                                last_val = Some(st.arr[*i + 1]);
                                *i += 1;
                                if *i >= *end {
                                    if !*swapped {
                                        st.done = true;
                                        st.hi_a = None;
                                        st.hi_b = None;
                                        st.verify_idx = Some(0);
                                        break;
                                    }
                                    *end = end.saturating_sub(1);
                                    *forward = false;
                                    *swapped = false;
                                    *i = *end;
                                }
                            } else {
                                if *i > *start {
                                    let idx = *i - 1;
                                    st.comparisons += 1;
                                    st.hi_a = Some(idx);
                                    st.hi_b = Some(idx + 1);
                                    if st.arr[idx] > st.arr[idx + 1] {
                                        st.arr.swap(idx, idx + 1);
                                        st.writes += 2;
                                        st.hi_is_swap = true;
                                        *swapped = true;
                                    } else {
                                        st.hi_is_swap = false;
                                    }
                                    last_val = Some(st.arr[idx]);
                                    *i -= 1;
                                }
                                if *i <= *start {
                                    if !*swapped {
                                        st.done = true;
                                        st.hi_a = None;
                                        st.hi_b = None;
                                        st.verify_idx = Some(0);
                                        break;
                                    }
                                    *start += 1;
                                    *forward = true;
                                    *swapped = false;
                                    *i = *start;
                                }
                            }
                        }
                    }
                }
                if is_live {
                    let t1 = unsafe { core::arch::x86_64::_rdtsc() };
                    st.sort_cycles = st.sort_cycles.saturating_add(t1.wrapping_sub(t0));
                }
                if st.sound_on {
                    if let Some(v) = last_val {
                        let max_v = st.arr.len().max(1) as u32;
                        let f = 220 + ((v * 660) / max_v);
                        if f.abs_diff(st.last_freq) >= 10 {
                            st.last_freq = f;
                            tone_freq = Some(f);
                        }
                    }
                }
                should_render = true;
            } else if let Some(vi) = st.verify_idx {
                let step = (st.arr.len() / 24).max(1);
                let next = vi + step;
                if next >= st.arr.len() {
                    st.verify_idx = None;
                    should_stop_audio = true;
                } else {
                    st.verify_idx = Some(next);
                    if st.sound_on {
                        let f = 260 + ((next as u32 * 640) / st.arr.len().max(1) as u32);
                        st.last_freq = f;
                        tone_freq = Some(f);
                    }
                }
                should_render = true;
            }
        }

        if st.dirty {
            st.dirty = false;
            should_render = true;
        }
    }

    if should_stop_audio {
        stop_audio();
    } else if let Some(freq) = tone_freq {
        play_audio_freq(freq);
    }

    if should_render {
        render();
    }
}

fn render() {
    let guard = STATE.lock();
    let Some(st) = guard.as_ref() else {
        return;
    };

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let top_h = 30usize;
        let bot_h = 24usize;
        let pad = 12usize;

        // Background
        f.fill_rect(0, 0, fb_w, fb_h, 14, 16, 24);

        // Top HUD
        f.fill_rect(0, 0, fb_w, top_h, 22, 26, 42);
        f.fill_rect(0, top_h - 1, fb_w, 1, 122, 162, 247);

        let src_lbl = match st.mode {
            VizMode::Bars => format!("N={}", st.arr.len()),
            VizMode::ImageSlices | VizMode::PixelRows => st
                .img
                .as_ref()
                .map(|i| format!("{} ({}x{})", i.name, i.w, i.h))
                .unwrap_or_else(|| String::from("Image")),
        };
        let status_lbl = if st.paused {
            "PAUSED"
        } else if st.done {
            "SORTED!"
        } else {
            "SORTING"
        };
        let left_hdr = format!(
            "ArnsSortViz | {} | {} | {}",
            st.algo.name(),
            st.mode.label(),
            src_lbl
        );
        f.draw_str_8x8(pad, 11, &left_hdr, 125, 207, 255, 1);

        let tsc_ms = interrupts::tsc_per_ms();
        let cpu_us = (st.sort_cycles.saturating_mul(1000)) / tsc_ms;
        let time_str = if cpu_us >= 1_000_000 {
            format!("{}.{:02}s", cpu_us / 1_000_000, (cpu_us % 1_000_000) / 10_000)
        } else {
            format!("{}.{:02}ms", cpu_us / 1000, (cpu_us % 1000) / 10)
        };
        let right_hdr = format!(
            "Cmp:{} Wrt:{} Spd:{}x CPU:{} [{}]",
            st.comparisons, st.writes, st.speed, time_str, status_lbl
        );
        let rx = fb_w.saturating_sub(right_hdr.len() * 8 + pad);
        let (sr, sg, sb) = if st.done {
            (158, 206, 106)
        } else if st.paused {
            (224, 175, 104)
        } else {
            (187, 154, 247)
        };
        f.draw_str_8x8(rx, 11, &right_hdr, sr, sg, sb, 1);

        let view_x = pad;
        let view_y = top_h + 10;
        let view_w = fb_w.saturating_sub(pad * 2);
        let view_h = fb_h.saturating_sub(top_h + bot_h + 20);

        match st.mode {
            VizMode::Bars => {
                let n = st.arr.len().max(1);
                for i in 0..n {
                    let x0 = view_x + (i * view_w) / n;
                    let x1 = view_x + ((i + 1) * view_w) / n;
                    let bw = x1.saturating_sub(x0).max(1);
                    let bw = if bw > 2 { bw - 1 } else { bw };
                    let val = st.arr[i] as usize;
                    let bh = (((val + 1) * view_h) / n).max(2);
                    let by = view_y + view_h - bh;

                    let (r, g, b) = if st.hi_a == Some(i) || st.hi_b == Some(i) {
                        if st.hi_is_swap {
                            (255, 75, 115) // Hot pink/red on swap/write
                        } else {
                            (255, 235, 100) // Bright yellow on compare
                        }
                    } else if let Some(vi) = st.verify_idx {
                        if i <= vi {
                            (158, 206, 106) // Verification green sweep
                        } else {
                            hsv_to_rgb(((val * 300) / n) as u32)
                        }
                    } else {
                        hsv_to_rgb(((val * 300) / n) as u32)
                    };

                    f.fill_rect(x0, by, bw, bh, r, g, b);
                }
            }
            VizMode::ImageSlices => {
                if let Some(ref img) = st.img {
                    // Fit image aspect ratio inside viewport
                    let iw = img.w;
                    let ih = img.h;
                    let (draw_w, draw_h) = if iw * view_h >= ih * view_w {
                        (view_w, (view_w * ih / iw.max(1)).max(1))
                    } else {
                        ((view_h * iw / ih.max(1)).max(1), view_h)
                    };
                    let ox = view_x + (view_w - draw_w) / 2;
                    let oy = view_y + (view_h - draw_h) / 2;
                    let is_u32 = f.is_u32_fb();
                    let stride = f.stride();

                    // Precompute column mapping from draw_x -> shuffled source column
                    let mut col_lut = Vec::with_capacity(draw_w);
                    let mut col_hi = Vec::with_capacity(draw_w);
                    for dx in 0..draw_w {
                        let slot = (dx * iw) / draw_w;
                        let src_col = st.arr.get(slot).copied().unwrap_or(slot as u32) as usize;
                        col_lut.push(src_col.min(iw - 1));
                        let hi = st.hi_a == Some(slot) || st.hi_b == Some(slot);
                        col_hi.push(hi);
                    }

                    for dy in 0..draw_h {
                        let sy = (dy * ih) / draw_h;
                        let row_off = sy * iw * 3;
                        let py = oy + dy;
                        if is_u32 {
                            let row_dst = py * stride + ox;
                            for dx in 0..draw_w {
                                let p = row_off + col_lut[dx] * 3;
                                let (r, g, b) = if col_hi[dx] {
                                    if st.hi_is_swap { (255, 80, 120) } else { (255, 240, 110) }
                                } else {
                                    (img.rgb[p], img.rgb[p + 1], img.rgb[p + 2])
                                };
                                let px = f.pack_rgb(r, g, b);
                                if let Some(buf) = f.backbuffer_u32_mut() {
                                    buf[row_dst + dx] = px;
                                }
                            }
                        } else {
                            for dx in 0..draw_w {
                                let p = row_off + col_lut[dx] * 3;
                                f.put_pixel(ox + dx, py, img.rgb[p], img.rgb[p + 1], img.rgb[p + 2]);
                            }
                        }
                    }
                    f.draw_rect_outline(ox.saturating_sub(1), oy.saturating_sub(1), draw_w + 2, draw_h + 2, 65, 80, 120);
                }
            }
            VizMode::PixelRows => {
                if let Some(ref img) = st.img {
                    let iw = img.w;
                    let ih = img.h;
                    let pix_src: &[u8] = if st.pix_rgb.is_empty() {
                        &img.rgb
                    } else {
                        &st.pix_rgb
                    };
                    let (draw_w, draw_h) = if iw * view_h >= ih * view_w {
                        (view_w, (view_w * ih / iw.max(1)).max(1))
                    } else {
                        ((view_h * iw / ih.max(1)).max(1), view_h)
                    };
                    let ox = view_x + (view_w - draw_w) / 2;
                    let oy = view_y + (view_h - draw_h) / 2;
                    let is_u32 = f.is_u32_fb();
                    let stride = f.stride();

                    for dy in 0..draw_h {
                        let sy = (dy * ih) / draw_h;
                        let row_off = sy * iw * 3;
                        let py = oy + dy;
                        let is_scanline = !st.done && sy == st.pix_row;
                        if is_u32 {
                            let row_dst = py * stride + ox;
                            for dx in 0..draw_w {
                                let sx = (dx * iw) / draw_w;
                                let p = row_off + sx * 3;
                                let (r, g, b) = if is_scanline {
                                    (125, 207, 255)
                                } else {
                                    (pix_src[p], pix_src[p + 1], pix_src[p + 2])
                                };
                                let px = f.pack_rgb(r, g, b);
                                if let Some(buf) = f.backbuffer_u32_mut() {
                                    buf[row_dst + dx] = px;
                                }
                            }
                        } else {
                            for dx in 0..draw_w {
                                let sx = (dx * iw) / draw_w;
                                let p = row_off + sx * 3;
                                f.put_pixel(ox + dx, py, pix_src[p], pix_src[p + 1], pix_src[p + 2]);
                            }
                        }
                    }
                    f.draw_rect_outline(ox.saturating_sub(1), oy.saturating_sub(1), draw_w + 2, draw_h + 2, 65, 80, 120);
                }
            }
        }

        // Bottom Hotkey Bar
        let by = fb_h - bot_h;
        f.fill_rect(0, by, fb_w, bot_h, 22, 26, 42);
        f.fill_rect(0, by, fb_w, 1, 56, 66, 98);
        let snd = if st.sound_on { "ON" } else { "OFF" };
        let hints = format!(
            "1-7/Tab:Algo  M:Mode(Bars/Slices/PixelSort)  Space:Pause  R:Shuffle  +/-:Speed  N:Size  A:Sound({})  Q/Esc:Quit",
            snd
        );
        f.draw_str_8x8(pad, by + 8, &hints, 165, 178, 215, 1);

        f.present();
    });
}
