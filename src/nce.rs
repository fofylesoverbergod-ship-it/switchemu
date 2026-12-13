//! NCE: native code execution of AArch64 guest code on an AArch64 host (Linux/Android).
//!
//! Guest memory lives at identical host addresses (see `Memory::fixed`). At load time we patch:
//!   * `svc #n`               -> `b tramp` that saves guest state and returns to the emulator
//!   * `mrs xt, tpidrro_el0`  -> `b tramp` that loads the guest TLS pointer from the context
//!   * `mrs/msr tpidr_el0`    -> `b tramp` using the context copy (host libc owns the real register)
//!   * `mrs xt, cntpct_el0`   -> `mrs xt, cntvct_el0` (physical counter is not readable at EL0 on Linux)
//! While guest code runs, TPIDR_EL0 points at the `Ctx`, so trampolines can find it without a free register.
//! Across a guest SVC, x17 (IP1) is clobbered, which the AArch64 ABI permits at call boundaries.
use crate::cpu::Cpu;
use crate::mem::Memory;
use std::arch::{asm, global_asm};
use std::mem::offset_of;

#[repr(C, align(16))]
pub struct Ctx {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub nzcv: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    pub tpidrro: u64,
    pub tpidr: u64,
    pub svc: u64,
    host_sp: u64,
    host_tpidr: u64,
    host_gpr: [u64; 12],
    host_d: [u64; 8],
    _pad: u64,
    pub q: [u128; 32],
    /// Guest tick = umulh(host_cntvct, cnt_mul) + cnt_off  (host counter rescaled to 19.2 MHz).
    pub cnt_mul: u64,
    pub cnt_off: u64,
}

const _: () = {
    assert!(offset_of!(Ctx, sp) == 0xF8);
    assert!(offset_of!(Ctx, pc) == 0x100);
    assert!(offset_of!(Ctx, nzcv) == 0x108);
    assert!(offset_of!(Ctx, fpcr) == 0x110);
    assert!(offset_of!(Ctx, fpsr) == 0x118);
    assert!(offset_of!(Ctx, tpidrro) == 0x120);
    assert!(offset_of!(Ctx, tpidr) == 0x128);
    assert!(offset_of!(Ctx, svc) == 0x130);
    assert!(offset_of!(Ctx, host_sp) == 0x138);
    assert!(offset_of!(Ctx, host_tpidr) == 0x140);
    assert!(offset_of!(Ctx, host_gpr) == 0x148);
    assert!(offset_of!(Ctx, host_d) == 0x1A8);
    assert!(offset_of!(Ctx, q) == 0x1F0);
    assert!(offset_of!(Ctx, cnt_mul) == 0x3F0);
    assert!(offset_of!(Ctx, cnt_off) == 0x3F8);
};

global_asm!(
    ".global switchemu_nce_enter",
    ".p2align 4",
    "switchemu_nce_enter:",
    "stp x19, x20, [x0, #0x148]",
    "stp x21, x22, [x0, #0x158]",
    "stp x23, x24, [x0, #0x168]",
    "stp x25, x26, [x0, #0x178]",
    "stp x27, x28, [x0, #0x188]",
    "stp x29, x30, [x0, #0x198]",
    "stp d8, d9, [x0, #0x1A8]",
    "stp d10, d11, [x0, #0x1B8]",
    "stp d12, d13, [x0, #0x1C8]",
    "stp d14, d15, [x0, #0x1D8]",
    "mov x1, sp",
    "str x1, [x0, #0x138]",
    "mrs x1, tpidr_el0",
    "str x1, [x0, #0x140]",
    "msr tpidr_el0, x0",
    "add x1, x0, #0x1F0",
    "ldp q0, q1, [x1, #0]",
    "ldp q2, q3, [x1, #32]",
    "ldp q4, q5, [x1, #64]",
    "ldp q6, q7, [x1, #96]",
    "ldp q8, q9, [x1, #128]",
    "ldp q10, q11, [x1, #160]",
    "ldp q12, q13, [x1, #192]",
    "ldp q14, q15, [x1, #224]",
    "ldp q16, q17, [x1, #256]",
    "ldp q18, q19, [x1, #288]",
    "ldp q20, q21, [x1, #320]",
    "ldp q22, q23, [x1, #352]",
    "ldp q24, q25, [x1, #384]",
    "ldp q26, q27, [x1, #416]",
    "ldp q28, q29, [x1, #448]",
    "ldp q30, q31, [x1, #480]",
    "ldr x1, [x0, #0x110]",
    "msr fpcr, x1",
    "ldr x1, [x0, #0x118]",
    "msr fpsr, x1",
    "ldr x1, [x0, #0x108]",
    "msr nzcv, x1",
    "ldr x1, [x0, #0xF8]",
    "mov sp, x1",
    "ldr x17, [x0, #0x100]",
    "ldp x2, x3, [x0, #0x10]",
    "ldp x4, x5, [x0, #0x20]",
    "ldp x6, x7, [x0, #0x30]",
    "ldp x8, x9, [x0, #0x40]",
    "ldp x10, x11, [x0, #0x50]",
    "ldp x12, x13, [x0, #0x60]",
    "ldp x14, x15, [x0, #0x70]",
    "ldr x16, [x0, #0x80]",
    "ldp x18, x19, [x0, #0x90]",
    "ldp x20, x21, [x0, #0xA0]",
    "ldp x22, x23, [x0, #0xB0]",
    "ldp x24, x25, [x0, #0xC0]",
    "ldp x26, x27, [x0, #0xD0]",
    "ldp x28, x29, [x0, #0xE0]",
    "ldr x30, [x0, #0xF0]",
    "ldp x0, x1, [x0, #0]",
    "br x17",
    "",
    // Reached from a trampoline: x17 = ctx, guest GPRs, sp, pc and svc id already stored.
    ".global switchemu_nce_exit",
    ".p2align 4",
    "switchemu_nce_exit:",
    "mrs x0, nzcv",
    "str x0, [x17, #0x108]",
    "mrs x0, fpcr",
    "str x0, [x17, #0x110]",
    "mrs x0, fpsr",
    "str x0, [x17, #0x118]",
    "add x0, x17, #0x1F0",
    "stp q0, q1, [x0, #0]",
    "stp q2, q3, [x0, #32]",
    "stp q4, q5, [x0, #64]",
    "stp q6, q7, [x0, #96]",
    "stp q8, q9, [x0, #128]",
    "stp q10, q11, [x0, #160]",
    "stp q12, q13, [x0, #192]",
    "stp q14, q15, [x0, #224]",
    "stp q16, q17, [x0, #256]",
    "stp q18, q19, [x0, #288]",
    "stp q20, q21, [x0, #320]",
    "stp q22, q23, [x0, #352]",
    "stp q24, q25, [x0, #384]",
    "stp q26, q27, [x0, #416]",
    "stp q28, q29, [x0, #448]",
    "stp q30, q31, [x0, #480]",
    "ldr x0, [x17, #0x140]",
    "msr tpidr_el0, x0",
    "ldr x0, [x17, #0x138]",
    "mov sp, x0",
    "ldp x19, x20, [x17, #0x148]",
    "ldp x21, x22, [x17, #0x158]",
    "ldp x23, x24, [x17, #0x168]",
    "ldp x25, x26, [x17, #0x178]",
    "ldp x27, x28, [x17, #0x188]",
    "ldp x29, x30, [x17, #0x198]",
    "ldp d8, d9, [x17, #0x1A8]",
    "ldp d10, d11, [x17, #0x1B8]",
    "ldp d12, d13, [x17, #0x1C8]",
    "ldp d14, d15, [x17, #0x1D8]",
    "ret",
);

unsafe extern "C" {
    fn switchemu_nce_enter(ctx: *mut Ctx);
    fn switchemu_nce_exit();
}

// ---- instruction encoders ----
fn stp(t1: u32, t2: u32, n: u32, off: u32) -> u32 { 0xA900_0000 | ((off / 8) & 0x7F) << 15 | t2 << 10 | n << 5 | t1 }
fn str_(t: u32, n: u32, off: u32) -> u32 { 0xF900_0000 | (off / 8) << 10 | n << 5 | t }
fn ldr_(t: u32, n: u32, off: u32) -> u32 { 0xF940_0000 | (off / 8) << 10 | n << 5 | t }
fn movz(d: u32, imm: u32, hw: u32) -> u32 { 0xD280_0000 | hw << 21 | (imm & 0xFFFF) << 5 | d }
fn movk(d: u32, imm: u32, hw: u32) -> u32 { 0xF280_0000 | hw << 21 | (imm & 0xFFFF) << 5 | d }
fn b(from: u64, to: u64) -> u32 {
    let off = to.wrapping_sub(from) as i64;
    assert!((-(1 << 27)..(1 << 27)).contains(&off), "NCE: branch out of range");
    0x1400_0000 | ((off >> 2) as u32 & 0x03FF_FFFF)
}
const MRS_TPIDR_X17: u32 = 0xD53B_D040 | 17;

pub const TRAMP_SLOT: u64 = 128;

/// Patch the code range [start, end) and emit trampolines into [tramp, tramp + tramp_len).
/// Returns the number of patched sites.
pub fn patch(mem: &mut Memory, start: u64, end: u64, tramp: u64, tramp_len: u64) -> Result<usize, String> {
    let exit = switchemu_nce_exit as usize as u64;
    let mut slot = tramp;
    let mut count = 0;
    let mut a = start;
    while a + 4 <= end {
        let w = mem.read_n(a, 4).map_err(|f| format!("patch read {:#x}", f.0))? as u32;
        let t = w & 0x1F;
        let code: Option<Vec<u32>> = if w & 0xFFE0_001F == 0xD400_0001 {
            // svc #id
            let id = (w >> 5) & 0xFFFF;
            let ret = a + 4;
            let mut c = vec![MRS_TPIDR_X17];
            for r in (0..16).step_by(2) { c.push(stp(r, r + 1, 17, r * 8)); }
            c.push(str_(16, 17, 0x80));
            for r in (18..30).step_by(2) { c.push(stp(r, r + 1, 17, r * 8)); }
            c.push(str_(30, 17, 0xF0));
            c.push(0x9100_03E0); // mov x0, sp
            c.push(str_(0, 17, 0xF8));
            c.push(movz(0, ret as u32, 0));
            c.push(movk(0, (ret >> 16) as u32, 1));
            c.push(movk(0, (ret >> 32) as u32, 2));
            c.push(movk(0, (ret >> 48) as u32, 3));
            c.push(str_(0, 17, 0x100));
            c.push(movz(0, id, 0));
            c.push(str_(0, 17, 0x130));
            let lit_index = c.len() + 2;
            let lit_index = lit_index + (lit_index & 1); // 8-byte align the literal
            c.push(0x5800_0000 | ((lit_index - c.len()) as u32) << 5); // ldr x0, =exit
            c.push(0xD61F_0000); // br x0
            while c.len() < lit_index { c.push(0xD503_201F); }
            c.push(exit as u32);
            c.push((exit >> 32) as u32);
            Some(c)
        } else if w & 0xFFFF_FFE0 == 0xD53B_D060 || w & 0xFFFF_FFE0 == 0xD53B_D040 {
            // mrs xt, tpidrro_el0 / tpidr_el0  ->  xt = ctx.tpidrro / ctx.tpidr
            if t == 31 { None } else {
                let off = if w & 0xFFFF_FFE0 == 0xD53B_D060 { 0x120 } else { 0x128 };
                Some(vec![0xD53B_D040 | t, ldr_(t, t, off), 0 /* b back */])
            }
        } else if w & 0xFFFF_FFE0 == 0xD51B_D040 {
            // msr tpidr_el0, xt  ->  ctx.tpidr = xt
            let s = if t == 16 { 17 } else { 16 };
            Some(vec![0xF81F_0FE0 | s, 0xD53B_D040 | s, str_(t, s, 0x128), 0xF841_07E0 | s, 0])
        } else if (w & 0xFFFF_FFE0 == 0xD53B_E020 || w & 0xFFFF_FFE0 == 0xD53B_E040) && t != 31 {
            // mrs xt, cntpct_el0 / cntvct_el0 -> guest ticks: umulh(cntvct, ctx.cnt_mul) + ctx.cnt_off
            let s = if t == 16 { 17 } else { 16 };
            Some(vec![
                0xF81F_0FE0 | s,             // str xs, [sp, #-16]!
                0xD53B_D040 | s,             // mrs xs, tpidr_el0  (ctx)
                ldr_(s, s, 0x3F0),           // xs = cnt_mul
                0xD53B_E040 | t,             // mrs xt, cntvct_el0
                0x9BC0_7C00 | s << 16 | t << 5 | t, // umulh xt, xt, xs
                0xD53B_D040 | s,             // mrs xs, tpidr_el0
                ldr_(s, s, 0x3F8),           // xs = cnt_off
                0x8B00_0000 | s << 16 | t << 5 | t, // add xt, xt, xs
                0xF841_07E0 | s,             // ldr xs, [sp], #16
                0,                           // b back
            ])
        } else {
            None
        };
        if let Some(mut c) = code {
            if slot + TRAMP_SLOT > tramp + tramp_len {
                return Err("NCE: trampoline area full".into());
            }
            let n = c.len();
            if c[n - 1] == 0 {
                c[n - 1] = b(slot + 4 * (n as u64 - 1), a + 4); // branch back after the patched instruction
            }
            for (k, word) in c.iter().enumerate() {
                mem.write_n(slot + 4 * k as u64, 4, *word as u64).unwrap();
            }
            mem.write_n(a, 4, b(a, slot) as u64).unwrap();
            slot += TRAMP_SLOT;
            count += 1;
        }
        a += 4;
    }
    sync_icache(start, end);
    sync_icache(tramp, slot);
    Ok(count)
}

/// Count patch sites so the caller can size the trampoline area.
pub fn count_sites(mem: &mut Memory, start: u64, end: u64) -> u64 {
    let mut n = 0;
    let mut a = start;
    while a + 4 <= end {
        let w = mem.read_n(a, 4).unwrap_or(0) as u32;
        if w & 0xFFE0_001F == 0xD400_0001 || w & 0xFFFF_FFC0 == 0xD53B_D040 || w & 0xFFFF_FFE0 == 0xD51B_D040
            || w & 0xFFFF_FFC0 == 0xD53B_E000
        {
            n += 1;
        }
        a += 4;
    }
    n
}

fn sync_icache(start: u64, end: u64) {
    if end <= start { return; }
    let ctr: u64;
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr) };
    let dline = 4u64 << ((ctr >> 16) & 0xF);
    let iline = 4u64 << (ctr & 0xF);
    unsafe {
        let mut a = start & !(dline - 1);
        while a < end { asm!("dc cvau, {}", in(reg) a); a += dline; }
        asm!("dsb ish");
        let mut a = start & !(iline - 1);
        while a < end { asm!("ic ivau, {}", in(reg) a); a += iline; }
        asm!("dsb ish", "isb");
    }
}

pub fn counter() -> u64 {
    let v: u64;
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) v) };
    v
}

/// 0.64 fixed-point factor converting host counter ticks to 19.2 MHz guest ticks.
pub fn tick_mul(freq: u64) -> u64 {
    if freq <= crate::kernel::TICK_HZ { u64::MAX } else { ((crate::kernel::TICK_HZ as u128) << 64).div_euclid(freq as u128) as u64 }
}

pub fn scale(cnt: u64, mul: u64) -> u64 {
    ((cnt as u128 * mul as u128) >> 64) as u64
}

pub fn counter_freq() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) v) };
    v.max(1)
}

impl Ctx {
    pub fn new() -> Box<Ctx> {
        // SAFETY: all-zero is a valid Ctx.
        unsafe { Box::new(std::mem::zeroed()) }
    }
}

/// Run `cpu` natively until it executes an SVC. Returns the SVC number; cpu.pc points after it.
pub fn run(ctx: &mut Ctx, cpu: &mut Cpu) -> u16 {
    ctx.x.copy_from_slice(&cpu.x);
    ctx.sp = cpu.sp;
    ctx.pc = cpu.pc;
    ctx.nzcv = (cpu.n as u64) << 31 | (cpu.z as u64) << 30 | (cpu.c as u64) << 29 | (cpu.v as u64) << 28;
    ctx.fpcr = cpu.fpcr;
    ctx.fpsr = cpu.fpsr;
    ctx.tpidrro = cpu.tpidrro;
    ctx.tpidr = cpu.tpidr;
    ctx.q = cpu.vr;
    unsafe { switchemu_nce_enter(ctx) };
    cpu.x.copy_from_slice(&ctx.x);
    cpu.sp = ctx.sp;
    cpu.pc = ctx.pc;
    cpu.n = ctx.nzcv >> 31 & 1 == 1;
    cpu.z = ctx.nzcv >> 30 & 1 == 1;
    cpu.c = ctx.nzcv >> 29 & 1 == 1;
    cpu.v = ctx.nzcv >> 28 & 1 == 1;
    cpu.fpcr = ctx.fpcr;
    cpu.fpsr = ctx.fpsr;
    cpu.tpidr = ctx.tpidr;
    cpu.vr = ctx.q;
    ctx.svc as u16
}
