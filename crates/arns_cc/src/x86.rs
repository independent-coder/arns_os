//! Minimal, verified x86_64 machine-code emitter and ELF64 Ring 3 binary builder.

use alloc::vec;
use alloc::vec::Vec;

pub const BASE_VADDR: u64 = 0x0000_0000_0040_0000;
const ELF_HDR_SIZE: usize = 64 + 56; // ELF64 header + 1 PT_LOAD program header = 120 bytes (0x78)

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Reg {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    Rbx = 3,
    Rsp = 4,
    Rbp = 5,
    Rsi = 6,
    Rdi = 7,
    R8 = 8,
    R9 = 9,
    R10 = 10,
    R11 = 11,
}

impl Reg {
    #[inline]
    fn lo(self) -> u8 {
        (self as u8) & 7
    }
    #[inline]
    fn hi(self) -> u8 {
        ((self as u8) >> 3) & 1
    }
}

#[derive(Clone, Copy)]
pub struct Label(pub usize);

pub struct CodeBuf {
    pub code: Vec<u8>,
    pub rodata: Vec<u8>,
    labels: Vec<Option<usize>>,
    /// `(patch_pos_in_code, target_label)` for rel32 jumps/calls.
    rel32_patches: Vec<(usize, usize)>,
    /// `(patch_pos_in_code, rodata_offset)` for `mov r64, imm64` pointing to rodata.
    rodata_patches: Vec<(usize, usize)>,
}

impl CodeBuf {
    pub fn new() -> Self {
        Self {
            code: Vec::with_capacity(1024),
            rodata: Vec::new(),
            labels: Vec::new(),
            rel32_patches: Vec::new(),
            rodata_patches: Vec::new(),
        }
    }

    pub fn new_label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    pub fn bind_label(&mut self, lbl: Label) {
        self.labels[lbl.0] = Some(self.code.len());
    }

    pub fn add_rodata(&mut self, bytes: &[u8]) -> usize {
        let off = self.rodata.len();
        self.rodata.extend_from_slice(bytes);
        off
    }

    #[inline]
    fn emit(&mut self, b: u8) {
        self.code.push(b);
    }

    #[inline]
    fn emit_slice(&mut self, s: &[u8]) {
        self.code.extend_from_slice(s);
    }

    #[inline]
    fn rex(&mut self, w: u8, r: u8, x: u8, b: u8) {
        self.emit(0x40 | (w << 3) | (r << 2) | (x << 1) | b);
    }

    pub fn mov_r64_imm64(&mut self, dst: Reg, imm: u64) {
        self.rex(1, 0, 0, dst.hi());
        self.emit(0xB8 + dst.lo());
        self.emit_slice(&imm.to_le_bytes());
    }

    pub fn mov_r64_rodata_addr(&mut self, dst: Reg, ro_off: usize) {
        self.rex(1, 0, 0, dst.hi());
        self.emit(0xB8 + dst.lo());
        let patch_pos = self.code.len();
        self.emit_slice(&0u64.to_le_bytes());
        self.rodata_patches.push((patch_pos, ro_off));
    }

    pub fn mov_r64_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(1, src.hi(), 0, dst.hi());
        self.emit(0x89);
        self.emit(0xC0 | (src.lo() << 3) | dst.lo());
    }

    pub fn push_r64(&mut self, r: Reg) {
        if r.hi() != 0 {
            self.rex(0, 0, 0, 1);
        }
        self.emit(0x50 + r.lo());
    }

    pub fn pop_r64(&mut self, r: Reg) {
        if r.hi() != 0 {
            self.rex(0, 0, 0, 1);
        }
        self.emit(0x58 + r.lo());
    }

    /// `sub rsp, imm32`
    pub fn sub_rsp_imm32(&mut self, imm: u32) {
        self.emit_slice(&[0x48, 0x81, 0xEC]);
        self.emit_slice(&imm.to_le_bytes());
    }

    /// `add rsp, imm32`
    pub fn add_rsp_imm32(&mut self, imm: u32) {
        self.emit_slice(&[0x48, 0x81, 0xC4]);
        self.emit_slice(&imm.to_le_bytes());
    }

    /// `mov dst, [rbp + disp32]`
    pub fn load_rbp(&mut self, dst: Reg, disp: i32) {
        self.rex(1, dst.hi(), 0, 0);
        self.emit(0x8B);
        self.emit(0x85 | (dst.lo() << 3));
        self.emit_slice(&disp.to_le_bytes());
    }

    /// `mov [rbp + disp32], src`
    pub fn store_rbp(&mut self, disp: i32, src: Reg) {
        self.rex(1, src.hi(), 0, 0);
        self.emit(0x89);
        self.emit(0x85 | (src.lo() << 3));
        self.emit_slice(&disp.to_le_bytes());
    }

    /// `lea dst, [rbp + disp32]`
    pub fn lea_rbp(&mut self, dst: Reg, disp: i32) {
        self.rex(1, dst.hi(), 0, 0);
        self.emit(0x8D);
        self.emit(0x85 | (dst.lo() << 3));
        self.emit_slice(&disp.to_le_bytes());
    }

    /// `mov rax, [rcx + rax*8]`
    pub fn load_rcx_rax_x8(&mut self) {
        self.emit_slice(&[0x48, 0x8B, 0x04, 0xC1]);
    }

    /// `mov [rcx + rdx*8], rax`
    pub fn store_rcx_rdx_x8_rax(&mut self) {
        self.emit_slice(&[0x48, 0x89, 0x04, 0xD1]);
    }

    pub fn add_r64_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(1, src.hi(), 0, dst.hi());
        self.emit(0x01);
        self.emit(0xC0 | (src.lo() << 3) | dst.lo());
    }

    pub fn sub_r64_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(1, src.hi(), 0, dst.hi());
        self.emit(0x29);
        self.emit(0xC0 | (src.lo() << 3) | dst.lo());
    }

    pub fn imul_r64_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(1, dst.hi(), 0, src.hi());
        self.emit_slice(&[0x0F, 0xAF]);
        self.emit(0xC0 | (dst.lo() << 3) | src.lo());
    }

    pub fn cqo(&mut self) {
        self.emit_slice(&[0x48, 0x99]);
    }

    pub fn idiv_r64(&mut self, src: Reg) {
        self.rex(1, 0, 0, src.hi());
        self.emit(0xF7);
        self.emit(0xF8 | src.lo());
    }

    pub fn neg_r64(&mut self, r: Reg) {
        self.rex(1, 0, 0, r.hi());
        self.emit(0xF7);
        self.emit(0xD8 | r.lo());
    }

    pub fn cmp_r64_r64(&mut self, a: Reg, b: Reg) {
        self.rex(1, b.hi(), 0, a.hi());
        self.emit(0x39);
        self.emit(0xC0 | (b.lo() << 3) | a.lo());
    }

    pub fn test_r64_r64(&mut self, a: Reg, b: Reg) {
        self.rex(1, b.hi(), 0, a.hi());
        self.emit(0x85);
        self.emit(0xC0 | (b.lo() << 3) | a.lo());
    }

    /// `setcc al; movzx rax, al`
    pub fn setcc_rax(&mut self, cc_op2: u8) {
        self.emit_slice(&[0x0F, cc_op2, 0xC0]); // setcc al
        self.emit_slice(&[0x48, 0x0F, 0xB6, 0xC0]); // movzx rax, al
    }

    pub fn jmp(&mut self, lbl: Label) {
        self.emit(0xE9);
        let pos = self.code.len();
        self.emit_slice(&0i32.to_le_bytes());
        self.rel32_patches.push((pos, lbl.0));
    }

    pub fn jz(&mut self, lbl: Label) {
        self.emit_slice(&[0x0F, 0x84]);
        let pos = self.code.len();
        self.emit_slice(&0i32.to_le_bytes());
        self.rel32_patches.push((pos, lbl.0));
    }

    pub fn jnz(&mut self, lbl: Label) {
        self.emit_slice(&[0x0F, 0x85]);
        let pos = self.code.len();
        self.emit_slice(&0i32.to_le_bytes());
        self.rel32_patches.push((pos, lbl.0));
    }

    pub fn call(&mut self, lbl: Label) {
        self.emit(0xE8);
        let pos = self.code.len();
        self.emit_slice(&0i32.to_le_bytes());
        self.rel32_patches.push((pos, lbl.0));
    }

    pub fn ret(&mut self) {
        self.emit(0xC3);
    }

    pub fn syscall(&mut self) {
        self.emit_slice(&[0x0F, 0x05]);
    }

    /// Emit compact x86_64 runtime helper `print_i64(rdi = val, rsi = newline_flag)`
    /// using stack buffer and `SYS_WRITE (rax=1, rdi=1, rsi=buf, rdx=len)`.
    pub fn emit_print_i64_helper(&mut self, lbl: Label) {
        self.bind_label(lbl);
        self.push_r64(Reg::Rbp);
        self.mov_r64_r64(Reg::Rbp, Reg::Rsp);
        self.sub_rsp_imm32(48); // [rbp-32 .. rbp-1] decimal buffer, [rbp-40] newline flag, [rbp-48] neg flag
        self.store_rbp(-40, Reg::Rsi);

        // Save rdi (value) in rax; check if negative
        self.mov_r64_r64(Reg::Rax, Reg::Rdi);
        self.mov_r64_imm64(Reg::R8, 0);
        self.store_rbp(-48, Reg::R8); // neg = 0

        let lbl_nonneg = self.new_label();
        // test rax, rax; jns lbl_nonneg (0x79 rel8 — use cmp/jge via test + jnl/setl)
        self.mov_r64_imm64(Reg::Rcx, 0);
        self.cmp_r64_r64(Reg::Rax, Reg::Rcx);
        // jge rel32 (0F 8D)
        self.emit_slice(&[0x0F, 0x8D]);
        let p_jge = self.code.len();
        self.emit_slice(&0i32.to_le_bytes());
        self.rel32_patches.push((p_jge, lbl_nonneg.0));

        self.neg_r64(Reg::Rax);
        self.mov_r64_imm64(Reg::R8, 1);
        self.store_rbp(-48, Reg::R8); // neg = 1

        self.bind_label(lbl_nonneg);
        // r9 = write pointer starting at rbp - 2 (leave room for optional '\n' at rbp - 1)
        // lea r9, [rbp - 1]
        self.emit_slice(&[0x4C, 0x8D, 0x4D, 0xFF]);
        // r10 = end pointer (rbp - 1)
        self.mov_r64_r64(Reg::R10, Reg::R9);

        // If newline flag != 0, write '\n' at [r10] and increment r10
        let lbl_no_nl = self.new_label();
        self.load_rbp(Reg::R8, -40);
        self.test_r64_r64(Reg::R8, Reg::R8);
        self.jz(lbl_no_nl);
        // mov byte ptr [r10], 0x0A
        self.emit_slice(&[0x41, 0xC6, 0x02, 0x0A]);
        // inc r10 (49 FF C2)
        self.emit_slice(&[0x49, 0xFF, 0xC2]);
        self.bind_label(lbl_no_nl);

        // Convert rax to ASCII digits backwards from r9
        // r11 = 10
        self.mov_r64_imm64(Reg::R11, 10);
        let lbl_digit_loop = self.new_label();
        self.bind_label(lbl_digit_loop);
        // xor rdx, rdx (48 31 D2)
        self.emit_slice(&[0x48, 0x31, 0xD2]);
        // div r11 (49 F7 F3) -> rax = quot, rdx = rem
        self.emit_slice(&[0x49, 0xF7, 0xF3]);
        // add dl, '0' (80 C2 30)
        self.emit_slice(&[0x80, 0xC2, 0x30]);
        // dec r9 (49 FF C9)
        self.emit_slice(&[0x49, 0xFF, 0xC9]);
        // mov [r9], dl (41 88 11)
        self.emit_slice(&[0x41, 0x88, 0x11]);
        self.test_r64_r64(Reg::Rax, Reg::Rax);
        self.jnz(lbl_digit_loop);

        // If neg != 0, prepend '-'
        let lbl_no_minus = self.new_label();
        self.load_rbp(Reg::R8, -48);
        self.test_r64_r64(Reg::R8, Reg::R8);
        self.jz(lbl_no_minus);
        self.emit_slice(&[0x49, 0xFF, 0xC9]); // dec r9
        self.emit_slice(&[0x41, 0xC6, 0x01, b'-']); // mov byte ptr [r9], '-'
        self.bind_label(lbl_no_minus);

        // SYS_WRITE(1, r9, r10 - r9)
        self.mov_r64_r64(Reg::Rdx, Reg::R10);
        self.sub_r64_r64(Reg::Rdx, Reg::R9);
        self.mov_r64_r64(Reg::Rsi, Reg::R9);
        self.mov_r64_imm64(Reg::Rdi, 1);
        self.mov_r64_imm64(Reg::Rax, 1);
        self.syscall();

        self.mov_r64_r64(Reg::Rsp, Reg::Rbp);
        self.pop_r64(Reg::Rbp);
        self.ret();
    }

    /// Finalize all patches and wrap into a valid x86_64 ELF64 binary linked at `BASE_VADDR`.
    pub fn build_elf64(mut self, entry_off: usize) -> Result<Vec<u8>, &'static str> {
        // Patch rel32 jumps/calls
        for &(pos, lbl_id) in &self.rel32_patches {
            let target = self.labels[lbl_id].ok_or("Unbound label in codegen")?;
            let rel = (target as i64) - ((pos + 4) as i64);
            let rel32 = i32::try_from(rel).map_err(|_| "Jump offset overflow")?;
            self.code[pos..pos + 4].copy_from_slice(&rel32.to_le_bytes());
        }

        // Align rodata right after code
        let code_vaddr = BASE_VADDR + ELF_HDR_SIZE as u64;
        let rodata_vaddr = code_vaddr + self.code.len() as u64;
        for &(pos, ro_off) in &self.rodata_patches {
            let addr = rodata_vaddr + ro_off as u64;
            self.code[pos..pos + 8].copy_from_slice(&addr.to_le_bytes());
        }

        let total_len = ELF_HDR_SIZE + self.code.len() + self.rodata.len();
        let mut elf = vec![0u8; total_len];

        // ELF64 Header (64 bytes)
        elf[0..4].copy_from_slice(b"\x7FELF");
        elf[4] = 2; // ELFCLASS64
        elf[5] = 1; // ELFDATA2LSB
        elf[6] = 1; // EV_CURRENT
        elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        elf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        elf[20..24].copy_from_slice(&1u32.to_le_bytes());
        let entry_va = code_vaddr + entry_off as u64;
        elf[24..32].copy_from_slice(&entry_va.to_le_bytes());
        elf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        elf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        elf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        elf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

        // Program Header: single PT_LOAD (PF_R | PF_X | PF_W)
        let ph = 64usize;
        elf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        elf[ph + 4..ph + 8].copy_from_slice(&7u32.to_le_bytes()); // PF_R | PF_W | PF_X
        elf[ph + 8..ph + 16].copy_from_slice(&0u64.to_le_bytes()); // p_offset
        elf[ph + 16..ph + 24].copy_from_slice(&BASE_VADDR.to_le_bytes());
        elf[ph + 24..ph + 32].copy_from_slice(&BASE_VADDR.to_le_bytes());
        let fsz = total_len as u64;
        elf[ph + 32..ph + 40].copy_from_slice(&fsz.to_le_bytes());
        elf[ph + 40..ph + 48].copy_from_slice(&fsz.to_le_bytes());
        elf[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());

        // Copy code + rodata
        let code_end = ELF_HDR_SIZE + self.code.len();
        elf[ELF_HDR_SIZE..code_end].copy_from_slice(&self.code);
        elf[code_end..].copy_from_slice(&self.rodata);

        Ok(elf)
    }
}
