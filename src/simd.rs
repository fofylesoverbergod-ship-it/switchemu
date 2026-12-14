// AArch64 SIMD & floating point: scalar FP, AdvSIMD vector ops, FP/SIMD loads & stores.
// Submodule of cpu so it can use Cpu's private register helpers.
use super::{bit, field, sext, Cpu, Step};
use crate::mem::{Fault, Memory};

type R = Result<Step, String>;

fn m128(es: u32) -> u128 {
    if es >= 128 { u128::MAX } else { (1u128 << es) - 1 }
}
fn lane(v: u128, idx: u32, es: u32) -> u64 {
    ((v >> (idx * es)) & m128(es)) as u64
}
fn set_lane(v: &mut u128, idx: u32, es: u32, val: u64) {
    let m = m128(es) << (idx * es);
    *v = (*v & !m) | (((val as u128) & m128(es)) << (idx * es));
}
fn to_f(bits: u64, es: u32) -> f64 {
    if es == 32 { f32::from_bits(bits as u32) as f64 } else { f64::from_bits(bits) }
}
fn from_f(v: f64, es: u32) -> u64 {
    if es == 32 { (v as f32).to_bits() as u64 } else { v.to_bits() }
}
fn fmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else if a > b { a } else { b }
}
fn fmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else if a < b { a } else { b }
}
fn all_ones(es: u32) -> u64 {
    if es == 64 { u64::MAX } else { (1u64 << es) - 1 }
}

// VFPExpandImm for FMOV (scalar immediate / vector cmode 1111).
fn fp_imm(imm8: u32, double: bool) -> u64 {
    let a = (imm8 >> 7) as u64 & 1;
    let b = (imm8 >> 6) as u64 & 1;
    let cd = (imm8 >> 4) as u64 & 3;
    let efgh = imm8 as u64 & 0xF;
    if double {
        (a << 63) | ((b ^ 1) << 62) | (if b == 1 { 0xFF } else { 0 } << 54) | (cd << 52) | (efgh << 48)
    } else {
        (a << 31) | ((b ^ 1) << 30) | (if b == 1 { 0x1F } else { 0 } << 25) | (cd << 23) | (efgh << 19)
    }
}

// AdvSIMDExpandImm -> 64-bit pattern (replicated into both halves by the caller).
fn simd_imm(op: u32, cmode: u32, imm8: u32) -> u64 {
    let i = imm8 as u64;
    let rep32 = |x: u64| x | (x << 32);
    let rep16 = |x: u64| x | (x << 16) | (x << 32) | (x << 48);
    match cmode >> 1 {
        0..=3 => rep32(i << (8 * (cmode >> 1))),
        4 | 5 => rep16(i << (8 * ((cmode >> 1) & 1))),
        6 => rep32(if cmode & 1 == 0 { (i << 8) | 0xFF } else { (i << 16) | 0xFFFF }),
        _ => {
            if cmode & 1 == 0 {
                if op == 0 {
                    i * 0x0101_0101_0101_0101
                } else {
                    (0..8).fold(0, |acc, b| if (i >> b) & 1 == 1 { acc | (0xFFu64 << (b * 8)) } else { acc })
                }
            } else if op == 0 {
                rep32(fp_imm(imm8, false))
            } else {
                fp_imm(imm8, true)
            }
        }
    }
}

impl Cpu {
    fn vlo(&self, r: u32, es: u32) -> u64 {
        lane(self.vr[r as usize], 0, es)
    }
    // Scalar write: zero the rest of the vector register.
    fn vset(&mut self, r: u32, es: u32, val: u64) {
        self.vr[r as usize] = (val as u128) & m128(es);
    }
    fn fget(&self, r: u32, es: u32) -> f64 {
        to_f(self.vlo(r, es), es)
    }
    fn fset(&mut self, r: u32, es: u32, v: f64) {
        self.vset(r, es, from_f(v, es));
    }
    fn fcmp_flags(&mut self, a: f64, b: f64) {
        let (n, z, c, v) = if a.is_nan() || b.is_nan() {
            (false, false, true, true)
        } else if a == b {
            (false, true, true, false)
        } else if a < b {
            (true, false, false, false)
        } else {
            (false, false, true, false)
        };
        self.n = n;
        self.z = z;
        self.c = c;
        self.v = v;
    }

    fn ld_v(mem: &mut Memory, addr: u64, size: usize) -> Result<u128, Fault> {
        let mut b = [0u8; 16];
        mem.read(addr, &mut b[..size])?;
        Ok(u128::from_le_bytes(b))
    }
    fn st_v(mem: &mut Memory, addr: u64, size: usize, v: u128) -> Result<(), Fault> {
        mem.write(addr, &v.to_le_bytes()[..size])
    }

    #[inline(never)]
    pub(super) fn simd_ldst(&mut self, mem: &mut Memory, i: u32, pc: u64) -> R {
        let rt = field(i, 0, 5);
        let rn = field(i, 5, 5);
        let rm = field(i, 16, 5);
        let mf = |f: Fault| format!("simd data fault at {:#x} (pc {:#x})", f.0, pc);

        if i & 0xBF20_0000 == 0x0C00_0000 || i & 0xBFA0_0000 == 0x0C80_0000 {
            // LD1-4 / ST1-4 (multiple structures), optional post-index
            let q = bit(i, 30) == 1;
            let load = bit(i, 22) == 1;
            let (rpt, selem) = match field(i, 12, 4) {
                0b0000 => (1, 4),
                0b0010 => (4, 1),
                0b0100 => (1, 3),
                0b0110 => (3, 1),
                0b0111 => (1, 1),
                0b1000 => (1, 2),
                0b1010 => (2, 1),
                _ => return Err(format!("bad ld/st multiple {:#010x} at {:#x}", i, pc)),
            };
            let es = 8u32 << field(i, 10, 2);
            let eb = (es / 8) as u64;
            let n = (if q { 128 } else { 64 }) / es;
            let base = self.rsp(rn);
            let mut addr = base;
            if load {
                for r in 0..rpt {
                    for s in 0..selem {
                        let t = ((rt + r + s) % 32) as usize;
                        if !q { self.vr[t] = 0; }
                    }
                }
            }
            for r in 0..rpt {
                for e in 0..n {
                    for s in 0..selem {
                        let t = ((rt + r + s) % 32) as usize;
                        if load {
                            let v = mem.read_n(addr, eb as usize).map_err(mf)?;
                            set_lane(&mut self.vr[t], e, es, v);
                        } else {
                            mem.write_n(addr, eb as usize, lane(self.vr[t], e, es)).map_err(mf)?;
                        }
                        addr += eb;
                    }
                }
            }
            if bit(i, 23) == 1 {
                let off = if rm == 31 { addr - base } else { self.r(rm) };
                self.wsp(rn, base.wrapping_add(off));
            }
            return Ok(Step::Ok);
        }
        if i & 0xBF9F_0000 == 0x0D00_0000 || i & 0xBF80_0000 == 0x0D80_0000 {
            // LD1-4 / ST1-4 (single structure, one lane) and LD1R-LD4R, optional post-index
            let q = bit(i, 30) == 1;
            let load = bit(i, 22) == 1;
            let opc = field(i, 13, 3);
            let s = bit(i, 12);
            let size = field(i, 10, 2);
            let selem = (((opc & 1) << 1) | bit(i, 21)) + 1;
            let base = self.rsp(rn);
            let mut addr = base;
            if opc >> 1 == 3 {
                let es = 8u32 << size;
                let n = (if q { 128 } else { 64 }) / es;
                for k in 0..selem {
                    let v = mem.read_n(addr, (es / 8) as usize).map_err(mf)?;
                    let t = ((rt + k) % 32) as usize;
                    let mut out = 0u128;
                    for e in 0..n { set_lane(&mut out, e, es, v); }
                    self.vr[t] = out;
                    addr += (es / 8) as u64;
                }
            } else {
                let qv = bit(i, 30);
                let (es, idx) = match opc >> 1 {
                    0 => (8, (qv << 3) | (s << 2) | size),
                    1 => (16, (qv << 2) | (s << 1) | (size >> 1)),
                    _ if size & 1 == 0 => (32, (qv << 1) | s),
                    _ => (64, qv),
                };
                for k in 0..selem {
                    let t = ((rt + k) % 32) as usize;
                    if load {
                        let v = mem.read_n(addr, (es / 8) as usize).map_err(mf)?;
                        set_lane(&mut self.vr[t], idx, es, v);
                    } else {
                        mem.write_n(addr, (es / 8) as usize, lane(self.vr[t], idx, es)).map_err(mf)?;
                    }
                    addr += (es / 8) as u64;
                }
            }
            if bit(i, 23) == 1 {
                let off = if rm == 31 { addr - base } else { self.r(rm) };
                self.wsp(rn, base.wrapping_add(off));
            }
            return Ok(Step::Ok);
        }
        if i & 0x3B00_0000 == 0x1800_0000 {
            // LDR (literal, SIMD)
            let size = match field(i, 30, 2) { 0 => 4, 1 => 8, 2 => 16, _ => return Err(format!("bad simd literal at {:#x}", pc)) };
            let addr = pc.wrapping_add((sext(field(i, 5, 19) as u64, 19) << 2) as u64);
            self.vr[rt as usize] = Self::ld_v(mem, addr, size).map_err(mf)?;
            return Ok(Step::Ok);
        }
        if i & 0x3A00_0000 == 0x2800_0000 {
            // LDP / STP (SIMD)
            let size = match field(i, 30, 2) { 0 => 4usize, 1 => 8, 2 => 16, _ => return Err(format!("bad simd pair at {:#x}", pc)) };
            let imm = sext(field(i, 15, 7) as u64, 7) * size as i64;
            let rt2 = field(i, 10, 5);
            let mode = field(i, 23, 2);
            let base = self.rsp(rn);
            let addr = if mode == 1 { base } else { base.wrapping_add(imm as u64) };
            if bit(i, 22) == 1 {
                self.vr[rt as usize] = Self::ld_v(mem, addr, size).map_err(mf)?;
                self.vr[rt2 as usize] = Self::ld_v(mem, addr + size as u64, size).map_err(mf)?;
            } else {
                Self::st_v(mem, addr, size, self.vr[rt as usize]).map_err(mf)?;
                Self::st_v(mem, addr + size as u64, size, self.vr[rt2 as usize]).map_err(mf)?;
            }
            if mode == 1 || mode == 3 {
                self.wsp(rn, base.wrapping_add(imm as u64));
            }
            return Ok(Step::Ok);
        }
        if i & 0x3A00_0000 == 0x3800_0000 {
            // LDR/STR (SIMD) imm / reg / pre / post / unscaled
            let opc = field(i, 22, 2);
            let sz = field(i, 30, 2);
            let size: usize = if opc & 2 != 0 {
                if sz != 0 { return Err(format!("bad simd ld/st {:#010x} at {:#x}", i, pc)); }
                16
            } else {
                1 << sz
            };
            let base = self.rsp(rn);
            let (addr, wb) = if bit(i, 24) == 1 {
                (base.wrapping_add(field(i, 10, 12) as u64 * size as u64), None)
            } else if bit(i, 21) == 1 && field(i, 10, 2) == 2 {
                let s = if bit(i, 12) == 1 { size.trailing_zeros() } else { 0 };
                (base.wrapping_add(Self::extend(self.r(rm), field(i, 13, 3), s)), None)
            } else {
                let imm = sext(field(i, 12, 9) as u64, 9) as u64;
                match field(i, 10, 2) {
                    0 => (base.wrapping_add(imm), None),
                    1 => (base, Some(base.wrapping_add(imm))),
                    3 => (base.wrapping_add(imm), Some(base.wrapping_add(imm))),
                    _ => return Err(format!("bad simd ld/st {:#010x} at {:#x}", i, pc)),
                }
            };
            if opc & 1 == 1 {
                self.vr[rt as usize] = Self::ld_v(mem, addr, size).map_err(mf)?;
            } else {
                Self::st_v(mem, addr, size, self.vr[rt as usize]).map_err(mf)?;
            }
            if let Some(n) = wb {
                self.wsp(rn, n);
            }
            return Ok(Step::Ok);
        }
        Err(format!("unimplemented SIMD load/store {:#010x} at {:#x}", i, pc))
    }

    #[inline(never)]
    /// Vector / scalar "by element" ops: FMLA/FMLS/FMUL/FMULX and integer MLA/MLS/MUL.
    fn simd_by_elem(&mut self, i: u32, pc: u64) -> R {
        let scalar = bit(i, 28) == 1;
        let q = bit(i, 30) == 1;
        let u = bit(i, 29) == 1;
        let size = field(i, 22, 2);
        let op = field(i, 12, 4);
        let (h, l, m) = (bit(i, 11), bit(i, 21), bit(i, 20));
        let (rd, rn) = (field(i, 0, 5) as usize, field(i, 5, 5) as usize);
        let fp = matches!(op, 0x1 | 0x5 | 0x9);
        let (es, idx, rm) = if fp {
            match size {
                2 => (32, h << 1 | l, field(i, 16, 5)),
                3 => (64, h, field(i, 16, 5)),
                _ => return Err(format!("unimplemented by-element {:#010x} at {:#x}", i, pc)),
            }
        } else {
            match size {
                1 => (16, h << 2 | l << 1 | m, field(i, 16, 4)),
                2 => (32, h << 1 | l, field(i, 16, 5)),
                _ => return Err(format!("unimplemented by-element {:#010x} at {:#x}", i, pc)),
            }
        };
        let lanes = if scalar { 1 } else if q { 128 / es } else { 64 / es };
        let (vn, vm, vd) = (self.vr[rn], self.vr[rm as usize], self.vr[rd]);
        let e = lane(vm, idx, es);
        let mut out = if scalar { 0 } else { 0u128 };
        for k in 0..lanes {
            let a = lane(vn, k, es);
            let d = lane(vd, k, es);
            let r = if fp {
                let (x, y, z) = if es == 32 {
                    (f32::from_bits(a as u32) as f64, f32::from_bits(e as u32) as f64, f32::from_bits(d as u32) as f64)
                } else {
                    (f64::from_bits(a), f64::from_bits(e), f64::from_bits(d))
                };
                let v = match (op, u) {
                    (0x1, _) => x.mul_add(y, z),
                    (0x5, _) => (-x).mul_add(y, z),
                    _ => x * y,
                };
                let v = if es == 32 {
                    // compute FMA in f32 for exact rounding
                    let (x, y, z) = (f32::from_bits(a as u32), f32::from_bits(e as u32), f32::from_bits(d as u32));
                    (match op { 0x1 => x.mul_add(y, z), 0x5 => (-x).mul_add(y, z), _ => x * y }).to_bits() as u64
                } else {
                    v.to_bits()
                };
                v
            } else {
                let mask = if es == 64 { u64::MAX } else { (1u64 << es) - 1 };
                let p = a.wrapping_mul(e);
                (match op { 0x0 => d.wrapping_add(p), 0x4 => d.wrapping_sub(p), 0x8 => p, _ => return Err(format!("unimplemented by-element {:#010x} at {:#x}", i, pc)) }) & mask
            };
            set_lane(&mut out, k, es, r);
        }
        self.vr[rd] = out;
        Ok(Step::Ok)
    }

    pub(super) fn simd_dp(&mut self, i: u32, pc: u64) -> R {
        let unimpl = || Err(format!("unimplemented SIMD/FP {:#010x} at {:#x}", i, pc));
        if i & 0x7F00_0000 == 0x1F00_0000 {
            return self.fp_madd(i, pc);
        }
        if i & 0x7F20_0000 == 0x1E20_0000 {
            return self.fp_scalar(i, pc);
        }
        if i & 0xFF3E_0C00 == 0x5E28_0800 || i & 0xFFE0_8C00 == 0x5E00_0000 || i & 0xFFFF_0C00 == 0x4E28_0800 {
            return self.crypto(i, pc);
        }
        if i & 0xDF3E_0C00 == 0x5E20_0800 {
            return self.scalar_misc(i, pc);
        }
        if i & 0xDF20_0400 == 0x5E20_0400 {
            // scalar three-same: run the 128-bit vector form, keep the low element
            let opcode = field(i, 11, 5);
            let size = field(i, 22, 2);
            let es = if opcode >= 0b11000 { if size & 1 == 1 { 64 } else { 32 } } else { 8u32 << size };
            let rd = field(i, 0, 5) as usize;
            let keep = self.vr[rd];
            let r = self.simd_dp((i & !0x1000_0000) | 0x4000_0000, pc);
            if r.is_err() { self.vr[rd] = keep; return r.map_err(|e| e.replace("SIMD", "scalar SIMD")); }
            self.vr[rd] &= if es == 64 { u64::MAX as u128 } else { (1u128 << es) - 1 };
            return r;
        }
        if i & 0xDF80_0400 == 0x5F00_0400 && field(i, 19, 4) != 0 {
            // scalar shift by immediate: run the vector form on the low element only
            let es = if field(i, 22, 1) == 1 { 64 } else if field(i, 21, 1) == 1 { 32 } else if field(i, 20, 1) == 1 { 16 } else { 8 };
            let rd = field(i, 0, 5) as usize;
            let keep = self.vr[rd];
            let r = self.simd_dp((i & !0x1000_0000) | 0x4000_0000, pc);
            if r.is_err() { self.vr[rd] = keep; return r; }
            let mask = if es == 64 { u64::MAX as u128 } else { (1u128 << es) - 1 };
            self.vr[rd] &= mask;
            return r;
        }
        if i & 0x7F20_0000 == 0x1E00_0000 && field(i, 22, 2) < 2 {
            // Conversions between FP and fixed-point: SCVTF/UCVTF (rmode 00, opc 010/011), FCVTZS/FCVTZU (rmode 11, opc 000/001)
            let es = if field(i, 22, 2) == 0 { 32 } else { 64 };
            let sf = bit(i, 31) == 1;
            let fbits = 64 - field(i, 10, 6) as i32;
            let (rd, rn) = (field(i, 0, 5), field(i, 5, 5));
            let scale = 2f64.powi(fbits);
            match (field(i, 19, 2), field(i, 16, 3)) {
                (3, opc @ (0 | 1)) => {
                    let f = (self.fget(rn, es) * scale).trunc();
                    let v = match (opc == 0, sf) {
                        (true, true) => f as i64 as u64,
                        (true, false) => f as i32 as u32 as u64,
                        (false, true) => f as u64,
                        (false, false) => f as u32 as u64,
                    };
                    self.w(rd, v);
                }
                (0, opc @ (2 | 3)) => {
                    let x = self.r(rn);
                    let v = match (opc == 2, sf) {
                        (true, true) => x as i64 as f64,
                        (true, false) => x as u32 as i32 as f64,
                        (false, true) => x as f64,
                        (false, false) => x as u32 as f64,
                    };
                    self.fset(rd, es, v / scale);
                }
                _ => return unimpl(),
            }
            return Ok(Step::Ok);
        }
        if i & 0x9F00_0400 == 0x0F00_0000 || i & 0xDF00_0400 == 0x5F00_0000 {
            return self.simd_by_elem(i, pc);
        }
        if i & 0x9FF8_0C00 == 0x0F00_0400 {
            return self.simd_modimm(i);
        }
        if i & 0x9F80_0400 == 0x0F00_0400 {
            return self.simd_shift(i, pc);
        }
        if i & 0x9FE0_8400 == 0x0E00_0400 {
            return self.simd_copy(i, pc);
        }
        if i & 0xBFE0_8400 == 0x2E00_0000 {
            // EXT
            let q = bit(i, 30) == 1;
            let bytes = if q { 16 } else { 8 };
            let pos = field(i, 11, 4);
            let (n, m) = (self.vr[field(i, 5, 5) as usize], self.vr[field(i, 16, 5) as usize]);
            let mut out = 0u128;
            for k in 0..bytes {
                let s = k + pos;
                let b = if s < bytes { lane(n, s, 8) } else { lane(m, s - bytes, 8) };
                set_lane(&mut out, k, 8, b);
            }
            self.vr[field(i, 0, 5) as usize] = out;
            return Ok(Step::Ok);
        }
        if i & 0xBF20_8C00 == 0x0E00_0800 {
            // ZIP1/2, UZP1/2, TRN1/2
            let q = bit(i, 30) == 1;
            let es = 8u32 << field(i, 22, 2);
            let n = (if q { 128 } else { 64 }) / es;
            let (a, b) = (self.vr[field(i, 5, 5) as usize], self.vr[field(i, 16, 5) as usize]);
            let op = field(i, 12, 3);
            let part = (op >> 2) & 1;
            let mut out = 0u128;
            for k in 0..n {
                let v = match op & 3 {
                    1 => {
                        // UZP: even (part 0) / odd (part 1) elements of concat(a, b)
                        let j = 2 * k + part;
                        if j < n { lane(a, j, es) } else { lane(b, j - n, es) }
                    }
                    2 => {
                        let base = (k & !1) + part;
                        if k & 1 == 0 { lane(a, base, es) } else { lane(b, base, es) }
                    }
                    3 => {
                        let j = k / 2 + part * n / 2;
                        if k & 1 == 0 { lane(a, j, es) } else { lane(b, j, es) }
                    }
                    _ => return Err(format!("bad permute {:#010x} at {:#x}", i, pc)),
                };
                set_lane(&mut out, k, es, v);
            }
            self.vr[field(i, 0, 5) as usize] = out;
            return Ok(Step::Ok);
        }
        if i & 0xBF20_8C00 == 0x0E00_0000 {
            // TBL / TBX
            let q = bit(i, 30) == 1;
            let len = field(i, 13, 2) + 1;
            let rn = field(i, 5, 5);
            let tbx = bit(i, 12) == 1;
            let idx = self.vr[field(i, 16, 5) as usize];
            let rd = field(i, 0, 5) as usize;
            let mut out = if tbx { self.vr[rd] } else { 0 };
            for k in 0..(if q { 16 } else { 8 }) {
                let j = lane(idx, k, 8) as u32;
                if j < 16 * len {
                    let reg = self.vr[((rn + j / 16) % 32) as usize];
                    set_lane(&mut out, k, 8, lane(reg, j % 16, 8));
                } else if !tbx {
                    set_lane(&mut out, k, 8, 0);
                }
            }
            if !q { out &= u64::MAX as u128; }
            self.vr[rd] = out;
            return Ok(Step::Ok);
        }
        if i & 0x9F20_0400 == 0x0E20_0400 {
            return self.simd_three_same(i, pc);
        }
        if i & 0x9F20_0C00 == 0x0E20_0000 {
            return self.simd_three_diff(i, pc);
        }
        if i & 0xFFE0_FC00 == 0x5E00_0400 {
            // DUP (scalar, element) / MOV Bd|Hd|Sd|Dd, Vn.T[index]
            let imm5 = field(i, 16, 5);
            if imm5 & 0xF == 0 { return unimpl(); }
            let sz = imm5.trailing_zeros();
            let es = 8u32 << sz;
            let idx = imm5 >> (sz + 1);
            let v = lane(self.vr[field(i, 5, 5) as usize], idx, es);
            self.vr[field(i, 0, 5) as usize] = v as u128;
            return Ok(Step::Ok);
        }
        if i & 0x9F3E_0C00 == 0x0E20_0800 {
            return self.simd_two_misc(i, pc);
        }
        if i & 0x9F3E_0C00 == 0x0E30_0800 {
            return self.simd_across(i, pc);
        }
        unimpl()
    }

    fn fp_madd(&mut self, i: u32, pc: u64) -> R {
        let es = match field(i, 22, 2) { 0 => 32, 1 => 64, _ => return Err(format!("half-precision fma at {:#x}", pc)) };
        let (rd, rn, rm, ra) = (field(i, 0, 5), field(i, 5, 5), field(i, 16, 5), field(i, 10, 5));
        let (n, m, a) = (self.fget(rn, es), self.fget(rm, es), self.fget(ra, es));
        let r = match (bit(i, 21), bit(i, 15)) {
            (0, 0) => n.mul_add(m, a),
            (0, 1) => (-n).mul_add(m, a),
            (1, 0) => (-n).mul_add(m, -a),
            _ => n.mul_add(m, -a),
        };
        self.fset(rd, es, r);
        Ok(Step::Ok)
    }

    fn fp_scalar(&mut self, i: u32, pc: u64) -> R {
        let ty = field(i, 22, 2);
        let (rd, rn, rm) = (field(i, 0, 5), field(i, 5, 5), field(i, 16, 5));
        let es = match ty { 0 => 32, 1 => 64, 2 => 64, _ => return Err(format!("half-precision FP not supported at {:#x}", pc)) };
        let sf = bit(i, 31) == 1;

        if field(i, 10, 6) == 0 {
            // Conversions between FP and integer
            let rmode = field(i, 19, 2);
            let opc = field(i, 16, 3);
            let iw = if sf { 64 } else { 32 };
            let to_int = |f: f64, signed: bool| -> u64 {
                match (signed, sf) {
                    (true, true) => f as i64 as u64,
                    (true, false) => f as i32 as u32 as u64,
                    (false, true) => f as u64,
                    (false, false) => f as u32 as u64,
                }
            };
            match (rmode, opc) {
                (_, 0) | (_, 1) | (0, 4) | (0, 5) => {
                    let f = self.fget(rn, es);
                    let rounded = match (rmode, opc) {
                        (_, 4) | (_, 5) => f.round(),
                        (0, _) => f.round_ties_even(),
                        (1, _) => f.ceil(),
                        (2, _) => f.floor(),
                        _ => f.trunc(),
                    };
                    let v = to_int(rounded, opc == 0 || opc == 4);
                    self.w(rd, v);
                }
                (0, 2) => {
                    let x = self.r(rn);
                    let f = if sf { x as i64 as f64 } else { x as u32 as i32 as f64 };
                    self.fset(rd, es, f);
                }
                (0, 3) => {
                    let x = self.r(rn);
                    let f = if sf { x as f64 } else { x as u32 as f64 };
                    self.fset(rd, es, f);
                }
                (0, 6) => {
                    let v = self.vlo(rn, iw);
                    self.w(rd, v);
                }
                (0, 7) => {
                    let x = self.r(rn);
                    self.vset(rd, iw, x);
                }
                (1, 6) if ty == 2 => {
                    let v = lane(self.vr[rn as usize], 1, 64);
                    self.w(rd, v);
                }
                (1, 7) if ty == 2 => {
                    let x = self.r(rn);
                    set_lane(&mut self.vr[rd as usize], 1, 64, x);
                }
                _ => return Err(format!("unimplemented FP<->int conversion {:#010x} at {:#x}", i, pc)),
            }
            return Ok(Step::Ok);
        }
        if ty == 2 {
            return Err(format!("bad FP type at {:#x}", pc));
        }
        match field(i, 10, 2) {
            2 => {
                // 2-source
                let (a, b) = (self.fget(rn, es), self.fget(rm, es));
                let r = match field(i, 12, 4) {
                    0 => a * b,
                    1 => a / b,
                    2 => a + b,
                    3 => a - b,
                    4 => fmax(a, b),
                    5 => fmin(a, b),
                    6 => a.max(b),
                    7 => a.min(b),
                    8 => -(a * b),
                    _ => return Err(format!("bad FP 2-source at {:#x}", pc)),
                };
                self.fset(rd, es, r);
            }
            3 => {
                // FCSEL
                let v = if self.cond(field(i, 12, 4)) { self.vlo(rn, es) } else { self.vlo(rm, es) };
                self.vset(rd, es, v);
            }
            1 => {
                // FCCMP / FCCMPE
                if self.cond(field(i, 12, 4)) {
                    let (a, b) = (self.fget(rn, es), self.fget(rm, es));
                    self.fcmp_flags(a, b);
                } else {
                    let nzcv = field(i, 0, 4);
                    self.n = nzcv & 8 != 0;
                    self.z = nzcv & 4 != 0;
                    self.c = nzcv & 2 != 0;
                    self.v = nzcv & 1 != 0;
                }
            }
            _ => {
                if field(i, 10, 3) == 4 {
                    // FMOV (scalar, immediate)
                    self.vset(rd, es, fp_imm(field(i, 13, 8), es == 64));
                } else if field(i, 10, 4) == 8 {
                    // FCMP / FCMPE
                    let a = self.fget(rn, es);
                    let b = if bit(i, 3) == 1 { 0.0 } else { self.fget(rm, es) };
                    self.fcmp_flags(a, b);
                } else if field(i, 10, 5) == 0x10 {
                    // 1-source
                    let a = self.fget(rn, es);
                    match field(i, 15, 6) {
                        0 => { let v = self.vlo(rn, es); self.vset(rd, es, v); }
                        1 => self.fset(rd, es, a.abs()),
                        2 => self.fset(rd, es, -a),
                        3 => self.fset(rd, es, a.sqrt()),
                        4 => self.fset(rd, 32, a),
                        5 => self.fset(rd, 64, a),
                        8 | 14 | 15 => self.fset(rd, es, a.round_ties_even()),
                        9 => self.fset(rd, es, a.ceil()),
                        10 => self.fset(rd, es, a.floor()),
                        11 => self.fset(rd, es, a.trunc()),
                        12 => self.fset(rd, es, a.round()),
                        _ => return Err(format!("unimplemented FP 1-source {:#010x} at {:#x}", i, pc)),
                    }
                } else {
                    return Err(format!("unimplemented scalar FP {:#010x} at {:#x}", i, pc));
                }
            }
        }
        Ok(Step::Ok)
    }

    fn simd_modimm(&mut self, i: u32) -> R {
        let q = bit(i, 30) == 1;
        let op = bit(i, 29);
        let cmode = field(i, 12, 4);
        let imm8 = (field(i, 16, 3) << 5) | field(i, 5, 5);
        let rd = field(i, 0, 5) as usize;
        let imm = simd_imm(op, cmode, imm8);
        let full = if q { (imm as u128) | ((imm as u128) << 64) } else { imm as u128 };
        let qmask = if q { u128::MAX } else { u64::MAX as u128 };
        let shifted = cmode < 12 || cmode == 12 || cmode == 13;
        self.vr[rd] = if cmode < 12 && cmode & 1 == 1 {
            // ORR / BIC (immediate)
            let cur = self.vr[rd];
            (if op == 0 { cur | full } else { cur & !full }) & qmask
        } else if shifted && op == 1 {
            !full & qmask // MVNI
        } else {
            full // MOVI / FMOV
        };
        Ok(Step::Ok)
    }

    fn simd_shift(&mut self, i: u32, pc: u64) -> R {
        let q = bit(i, 30) == 1;
        let u = bit(i, 29) == 1;
        let immh = field(i, 19, 4);
        let immhb = field(i, 16, 7);
        let es = 8u32 << (31 - immh.leading_zeros());
        let (rd, rn) = (field(i, 0, 5) as usize, field(i, 5, 5) as usize);
        let src = self.vr[rn];
        let mut out = 0u128;
        match field(i, 11, 5) {
            0b00000 | 0b00010 => {
                // SSHR/USHR, SSRA/USRA
                let sh = 2 * es - immhb;
                let n = (if q { 128 } else { 64 }) / es;
                for k in 0..n {
                    let x = lane(src, k, es);
                    let mut r = if u {
                        if sh >= 64 { 0 } else { x >> sh }
                    } else {
                        (sext(x, es) >> sh.min(63)) as u64
                    };
                    if field(i, 11, 5) == 2 {
                        r = r.wrapping_add(lane(self.vr[rd], k, es));
                    }
                    set_lane(&mut out, k, es, r & all_ones(es));
                }
            }
            0b01010 if !u => {
                // SHL
                let sh = immhb - es;
                let n = (if q { 128 } else { 64 }) / es;
                for k in 0..n {
                    set_lane(&mut out, k, es, (lane(src, k, es) << sh) & all_ones(es));
                }
            }
            0b10100 => {
                // SSHLL/USHLL (UXTL/SXTL), "2" form when Q
                let sh = immhb - es;
                let n = 64 / es;
                let off = if q { n } else { 0 };
                for k in 0..n {
                    let x = lane(src, k + off, es);
                    let x = if u { x } else { sext(x, es) as u64 };
                    set_lane(&mut out, k, es * 2, (x << sh) & all_ones(es * 2));
                }
                self.vr[rd] = out;
                return Ok(Step::Ok);
            }
            0b10000 | 0b10001 if !u => {
                // SHRN / RSHRN (+ "2" form): es is the narrow element size
                let sh = 2 * es - immhb;
                let n = 64 / es;
                let round = if field(i, 11, 5) == 0b10001 { 1u128 << (sh - 1) } else { 0 };
                out = if q { src_keep_low(self.vr[rd]) } else { 0 };
                let off = if q { n } else { 0 };
                for k in 0..n {
                    let w = (lane(src, k, es * 2) as u128 + round) >> sh;
                    set_lane(&mut out, k + off, es, (w as u64) & all_ones(es));
                }
                self.vr[rd] = out;
                return Ok(Step::Ok);
            }
            _ => return Err(format!("unimplemented SIMD shift {:#010x} at {:#x}", i, pc)),
        }
        self.vr[rd] = out;
        Ok(Step::Ok)
    }

    fn simd_copy(&mut self, i: u32, pc: u64) -> R {
        let q = bit(i, 30) == 1;
        let imm5 = field(i, 16, 5);
        if imm5 & 0xF == 0 {
            return Err(format!("bad SIMD copy {:#010x} at {:#x}", i, pc));
        }
        let size = imm5.trailing_zeros();
        let es = 8u32 << size;
        let idx = imm5 >> (size + 1);
        let (rd, rn) = (field(i, 0, 5), field(i, 5, 5));
        let lanes = (if q { 128 } else { 64 }) / es;
        if bit(i, 29) == 1 {
            // INS (element)
            let src_idx = field(i, 11, 4) >> size;
            let val = lane(self.vr[rn as usize], src_idx, es);
            set_lane(&mut self.vr[rd as usize], idx, es, val);
            return Ok(Step::Ok);
        }
        match field(i, 11, 4) {
            0 | 1 => {
                let val = if field(i, 11, 4) == 0 { lane(self.vr[rn as usize], idx, es) } else { self.r(rn) };
                let mut out = 0u128;
                for k in 0..lanes {
                    set_lane(&mut out, k, es, val);
                }
                self.vr[rd as usize] = out;
            }
            3 => {
                let val = self.r(rn);
                set_lane(&mut self.vr[rd as usize], idx, es, val);
            }
            5 => {
                let v = sext(lane(self.vr[rn as usize], idx, es), es) as u64;
                self.w(rd, if q { v } else { v & 0xffff_ffff });
            }
            7 => {
                let v = lane(self.vr[rn as usize], idx, es);
                self.w(rd, v);
            }
            _ => return Err(format!("unimplemented SIMD copy {:#010x} at {:#x}", i, pc)),
        }
        Ok(Step::Ok)
    }

    fn simd_three_same(&mut self, i: u32, pc: u64) -> R {
        let q = bit(i, 30) == 1;
        let u = bit(i, 29) == 1;
        let size = field(i, 22, 2);
        let opcode = field(i, 11, 5);
        let (rd, rn, rm) = (field(i, 0, 5) as usize, field(i, 5, 5) as usize, field(i, 16, 5) as usize);
        let (a, b, d) = (self.vr[rn], self.vr[rm], self.vr[rd]);
        let qmask = if q { u128::MAX } else { u64::MAX as u128 };
        let bits = if q { 128 } else { 64 };

        if opcode == 0b00011 {
            let r = match (u, size) {
                (false, 0) => a & b,
                (false, 1) => a & !b,
                (false, 2) => a | b,
                (false, _) => a | !b,
                (true, 0) => a ^ b,
                (true, 1) => (d & a) | (!d & b),   // BSL
                (true, 2) => (d & !b) | (a & b),   // BIT
                (true, _) => (d & b) | (a & !b),   // BIF
            };
            self.vr[rd] = r & qmask;
            return Ok(Step::Ok);
        }

        let mut out = 0u128;
        if opcode >= 0b11000 {
            // Floating point, lanes of 32 or 64
            let es = if size & 1 == 1 { 64 } else { 32 };
            let hi = size >> 1;
            let n = bits / es;
            for k in 0..n {
                let (x, y, z) = (to_f(lane(a, k, es), es), to_f(lane(b, k, es), es), to_f(lane(d, k, es), es));
                let cmp = |c: bool| if c { all_ones(es) } else { 0 };
                let r = match (opcode, u, hi) {
                    (0b11010, false, 0) => from_f(x + y, es),
                    (0b11010, false, 1) => from_f(x - y, es),
                    (0b11010, true, 1) => from_f((x - y).abs(), es),
                    (0b11010, true, 0) => {
                        // FADDP: pairs from concat(a, b)
                        let src = |j: u32| if j < n { to_f(lane(a, j, es), es) } else { to_f(lane(b, j - n, es), es) };
                        from_f(src(2 * k) + src(2 * k + 1), es)
                    }
                    (0b11011, true, 0) | (0b11011, false, 0) => from_f(x * y, es),
                    (0b11111, true, 0) => from_f(x / y, es),
                    (0b11001, false, 0) => from_f(x.mul_add(y, z), es),
                    (0b11001, false, 1) => from_f((-x).mul_add(y, z), es),
                    (0b11110, false, 0) => from_f(fmax(x, y), es),
                    (0b11110, false, 1) => from_f(fmin(x, y), es),
                    (0b11000, false, 0) => from_f(x.max(y), es),
                    (0b11000, false, 1) => from_f(x.min(y), es),
                    (0b11100, false, 0) => cmp(x == y),
                    (0b11100, true, 0) => cmp(x >= y),
                    (0b11100, true, 1) => cmp(x > y),
                    _ => return Err(format!("unimplemented SIMD FP op {:#010x} at {:#x}", i, pc)),
                };
                set_lane(&mut out, k, es, r);
            }
            self.vr[rd] = out;
            return Ok(Step::Ok);
        }

        let es = 8u32 << size;
        let n = bits / es;
        for k in 0..n {
            let (x, y) = (lane(a, k, es), lane(b, k, es));
            let (sx, sy) = (sext(x, es), sext(y, es));
            let cmp = |c: bool| if c { all_ones(es) } else { 0 };
            let r = match (opcode, u) {
                (0b10000, false) => x.wrapping_add(y),
                (0b10000, true) => x.wrapping_sub(y),
                (0b10001, false) => cmp(x & y != 0),
                (0b10001, true) => cmp(x == y),
                (0b00110, false) => cmp(sx > sy),
                (0b00110, true) => cmp(x > y),
                (0b00111, false) => cmp(sx >= sy),
                (0b00111, true) => cmp(x >= y),
                // SABD / UABD, SABA / UABA (accumulate into the destination lane)
                (0b01110, false) => (sx as i128 - sy as i128).unsigned_abs() as u64,
                (0b01110, true) => x.abs_diff(y),
                (0b01111, false) => lane(self.vr[rd], k, es).wrapping_add((sx as i128 - sy as i128).unsigned_abs() as u64),
                (0b01111, true) => lane(self.vr[rd], k, es).wrapping_add(x.abs_diff(y)),
                // SHADD / UHADD, SRHADD / URHADD, SHSUB / UHSUB
                (0b00000, false) => ((sx as i128 + sy as i128) >> 1) as u64,
                (0b00000, true) => ((x as i128 + y as i128) >> 1) as u64,
                (0b00010, false) => ((sx as i128 + sy as i128 + 1) >> 1) as u64,
                (0b00010, true) => ((x as i128 + y as i128 + 1) >> 1) as u64,
                (0b00100, false) => ((sx as i128 - sy as i128) >> 1) as u64,
                (0b00100, true) => ((x as i128 - y as i128) >> 1) as u64,
                (0b01100, false) => sx.max(sy) as u64,
                (0b01100, true) => x.max(y),
                (0b01101, false) => sx.min(sy) as u64,
                (0b01101, true) => x.min(y),
                (0b10011, false) => x.wrapping_mul(y),
                // SQADD / UQADD / SQSUB / UQSUB (saturating)
                (0b00001, _) | (0b00101, _) => {
                    let (lo, hi): (i128, i128) = if u { (0, (1i128 << es) - 1) } else { (-(1i128 << (es - 1)), (1i128 << (es - 1)) - 1) };
                    let (p, q2) = if u { (x as i128, y as i128) } else { (sx as i128, sy as i128) };
                    let r = if opcode == 0b00001 { p + q2 } else { p - q2 };
                    if r < lo || r > hi { self.fpsr |= 1 << 27; }
                    r.clamp(lo, hi) as u64
                }
                (0b10010, false) => lane(self.vr[rd], k, es).wrapping_add(x.wrapping_mul(y)), // MLA
                (0b10010, true) => lane(self.vr[rd], k, es).wrapping_sub(x.wrapping_mul(y)),  // MLS
                (0b10111, false) | (0b10100, _) | (0b10101, _) => {
                    // ADDP / SMAXP / UMAXP / SMINP / UMINP over concat(a, b)
                    let src = |j: u32| if j < n { lane(a, j, es) } else { lane(b, j - n, es) };
                    let (p, q2) = (src(2 * k), src(2 * k + 1));
                    let (sp, sq) = (sext(p, es), sext(q2, es));
                    match (opcode, u) {
                        (0b10111, _) => p.wrapping_add(q2),
                        (0b10100, false) => sp.max(sq) as u64,
                        (0b10100, true) => p.max(q2),
                        (0b10101, false) => sp.min(sq) as u64,
                        _ => p.min(q2),
                    }
                }
                (0b01000, _) => {
                    // SSHL/USHL by signed amount in low byte of y
                    let sh = (y as u8) as i8 as i32;
                    if sh >= 0 {
                        if sh as u32 >= es { 0 } else { x << sh }
                    } else if u {
                        if (-sh) as u32 >= es { 0 } else { x >> -sh }
                    } else {
                        (sx >> (-sh).min(63)) as u64
                    }
                }
                _ => return Err(format!("unimplemented SIMD int op {:#010x} at {:#x}", i, pc)),
            };
            set_lane(&mut out, k, es, r & all_ones(es));
        }
        self.vr[rd] = out;
        Ok(Step::Ok)
    }

    /// Three registers of different widths: long (...L), wide (...W), narrow-high (...HN), MULL/MLAL.
    fn simd_three_diff(&mut self, i: u32, pc: u64) -> R {
        let q = bit(i, 30) == 1;
        let u = bit(i, 29) == 1;
        let size = field(i, 22, 2);
        let op = field(i, 12, 4);
        let (rd, rn, rm) = (field(i, 0, 5) as usize, field(i, 5, 5) as usize, field(i, 16, 5) as usize);
        let (a, b, d) = (self.vr[rn], self.vr[rm], self.vr[rd]);
        if op == 0xE {
            // PMULL / PMULL2: carry-less multiply (8-bit lanes or one 64-bit lane)
            let clmul = |x: u128, y: u128| { let mut r = 0u128; for k in 0..64 { if (y >> k) & 1 != 0 { r ^= x << k; } } r };
            let out = match size {
                0 => { let mut o = 0u128; for k in 0..8 { let j = k + if q { 8 } else { 0 }; set_lane(&mut o, k, 16, clmul(lane(a, j, 8) as u128, lane(b, j, 8) as u128) as u64); } o }
                3 => { let j = q as u32; clmul(lane(a, j, 64) as u128, lane(b, j, 64) as u128) }
                _ => return Err(format!("bad PMULL {:#010x} at {:#x}", i, pc)),
            };
            self.vr[rd] = out;
            return Ok(Step::Ok);
        }
        if size == 3 { return Err(format!("unimplemented SIMD/FP {:#010x} at {:#x}", i, pc)); }
        let es = 8u32 << size;
        let we = es * 2;
        let n = 64 / es; // narrow lanes in a half
        let half = if q { n } else { 0 };
        let ext = |v: u64, w: u32| -> i128 { if u { (v & ((1u128 << w) - 1) as u64) as i128 } else { ((v << (64 - w)) as i64 >> (64 - w)) as i128 } };
        let wm = (1u128 << we) - 1;
        // narrowing high (ADDHN/SUBHN + rounding forms): result goes to the low or high half of rd
        if op == 4 || op == 6 {
            let mut out = if q { d & (u64::MAX as u128) } else { 0 };
            for k in 0..n {
                let (x, y) = (lane(a, k, we) as u128, lane(b, k, we) as u128);
                let mut r = if op == 4 { x.wrapping_add(y) } else { x.wrapping_sub(y) } & wm;
                if u { r = (r + (1u128 << (es - 1))) & wm; } // RADDHN / RSUBHN
                set_lane(&mut out, k + half, es, (r >> es) as u64);
            }
            self.vr[rd] = out;
            return Ok(Step::Ok);
        }
        let mut out = 0u128;
        for k in 0..n {
            let xn = ext(lane(a, k + half, es), es);
            let yn = ext(lane(b, k + half, es), es);
            let xw = ext(lane(a, k, we), we);
            let acc = ext(lane(d, k, we), we);
            let r: i128 = match op {
                0 => xn + yn,
                1 => xw + yn,
                2 => xn - yn,
                3 => xw - yn,
                5 => acc + (xn - yn).abs(),
                7 => (xn - yn).abs(),
                8 => acc + xn * yn,
                0xA => acc - xn * yn,
                0xC => xn * yn,
                9 | 0xB | 0xD if !u => {
                    // SQDMLAL / SQDMLSL / SQDMULL: saturating doubling
                    let lim = (1i128 << (we - 1)) - 1;
                    let p = (2 * xn * yn).clamp(-lim - 1, lim);
                    let v = match op { 9 => acc + p, 0xB => acc - p, _ => p };
                    v.clamp(-lim - 1, lim)
                }
                _ => return Err(format!("unimplemented SIMD/FP {:#010x} at {:#x}", i, pc)),
            };
            set_lane(&mut out, k, we, (r as u128 & wm) as u64);
        }
        self.vr[rd] = out;
        Ok(Step::Ok)
    }

    fn simd_two_misc(&mut self, i: u32, pc: u64) -> R {
        let q = bit(i, 30) == 1;
        let u = bit(i, 29) == 1;
        let size = field(i, 22, 2);
        let opcode = field(i, 12, 5);
        let (rd, rn) = (field(i, 0, 5) as usize, field(i, 5, 5) as usize);
        let a = self.vr[rn];
        let bits = if q { 128 } else { 64 };
        let qmask = if q { u128::MAX } else { u64::MAX as u128 };
        let mut out = 0u128;

        // FCVTN/FCVTXN (narrow, writes the low or high half) and FCVTL (widen from the low or high half)
        if matches!((opcode, u), (0b10110, _)) && size < 2 {
            let mut half = 0u64;
            for k in 0..2 {
                let x = if size & 1 == 1 { f64::from_bits(lane(a, k, 64)) as f32 } else { half_to_f32(0) };
                half |= (x.to_bits() as u64) << (32 * k);
            }
            self.vr[rd] = if q { (self.vr[rd] & u64::MAX as u128) | ((half as u128) << 64) } else { half as u128 };
            return Ok(Step::Ok);
        }
        if opcode <= 1 && !(opcode == 1 && u) {
            // REV64 / REV32 / REV16: reverse elements inside each container
            let cont = match (opcode, u) { (0, false) => 64, (0, true) => 32, _ => 16 };
            let es = 8u32 << size;
            if es < cont {
                let per = cont / es;
                for k in 0..bits / es {
                    let base = k / per * per;
                    set_lane(&mut out, k, es, lane(a, base + (per - 1 - k % per), es));
                }
                self.vr[rd] = out & qmask;
                return Ok(Step::Ok);
            }
        }
        if (opcode == 0b00010 || opcode == 0b00110) && size < 3 {
            // SADDLP/UADDLP (pairwise add long), SADALP/UADALP (accumulate)
            let es = 8u32 << size;
            let we = es * 2;
            let ext = |v: u64| -> u64 { if u { v } else { (((v << (64 - es)) as i64) >> (64 - es)) as u64 } };
            let d = self.vr[rd];
            let mut o = 0u128;
            for k in 0..bits / we {
                let mut r = ext(lane(a, 2 * k, es)).wrapping_add(ext(lane(a, 2 * k + 1, es)));
                if opcode == 0b00110 { r = r.wrapping_add(lane(d, k, we)); }
                set_lane(&mut o, k, we, r & all_ones(we));
            }
            self.vr[rd] = o & qmask;
            return Ok(Step::Ok);
        }
        if (opcode, u) == (0b10011, true) && size < 3 {
            // SHLL/SHLL2: widen each element of the low/high half, shift left by the element size
            let es = 8u32 << size;
            let src = if q { a >> 64 } else { a & u64::MAX as u128 };
            let mut o = 0u128;
            for k in 0..64 / es {
                set_lane(&mut o, k, es * 2, lane(src, k, es) << es);
            }
            self.vr[rd] = o;
            return Ok(Step::Ok);
        }
        if (opcode, u) == (0b10111, false) && size & 1 == 1 {
            let src = if q { (a >> 64) as u64 } else { a as u64 };
            let lo = f32::from_bits(src as u32) as f64;
            let hi = f32::from_bits((src >> 32) as u32) as f64;
            self.vr[rd] = lo.to_bits() as u128 | ((hi.to_bits() as u128) << 64);
            return Ok(Step::Ok);
        }

        match (opcode, u) {
            (0b00101, false) if size == 0 => {
                for k in 0..bits / 8 {
                    set_lane(&mut out, k, 8, lane(a, k, 8).count_ones() as u64);
                }
            }
            (0b00101, true) if size == 0 => out = !a & qmask,
            (0b00101, true) if size == 1 => {
                for k in 0..bits / 8 {
                    set_lane(&mut out, k, 8, (lane(a, k, 8) as u8).reverse_bits() as u64);
                }
            }
            (0b10010, false) => {
                // XTN / XTN2
                let es = 8u32 << size;
                let n = 64 / es;
                out = if q { self.vr[rd] & (u64::MAX as u128) } else { 0 };
                let off = if q { n } else { 0 };
                for k in 0..n {
                    set_lane(&mut out, k + off, es, lane(a, k, es * 2) & all_ones(es));
                }
            }
            (0b01000..=0b01011, _) | (0b00000, false) => {
                let es = 8u32 << size;
                let n = bits / es;
                for k in 0..n {
                    let x = lane(a, k, es);
                    let sx = sext(x, es);
                    let cmp = |c: bool| if c { all_ones(es) } else { 0 };
                    let r = match (opcode, u) {
                        (0b01001, false) => cmp(x == 0),
                        (0b01000, false) => cmp(sx > 0),
                        (0b01000, true) => cmp(sx >= 0),
                        (0b01001, true) => cmp(sx <= 0),
                        (0b01010, false) => cmp(sx < 0),
                        (0b01011, false) => sx.unsigned_abs(),
                        (0b01011, true) => (sx as u64).wrapping_neg(),
                        (0b00000, false) => {
                            // REV64: reverse elements within each 64-bit chunk
                            let per = 64 / es;
                            let chunk = k / per;
                            lane(a, chunk * per + (per - 1 - k % per), es)
                        }
                        _ => return Err(format!("unimplemented SIMD misc {:#010x} at {:#x}", i, pc)),
                    };
                    set_lane(&mut out, k, es, r & all_ones(es));
                }
            }
            _ if size >= 2 || (0b11000..=0b11101).contains(&opcode) => {
                // FP two-reg misc
                let es = if size & 1 == 1 { 64 } else { 32 };
                let n = bits / es;
                for k in 0..n {
                    let xb = lane(a, k, es);
                    let x = to_f(xb, es);
                    let r = match (opcode, u, size >> 1) {
                        (0b01111, false, 1) => from_f(x.abs(), es),
                        (0b01111, true, 1) => from_f(-x, es),
                        (0b11111, true, 1) => from_f(x.sqrt(), es),
                        (0b11101, false, 0) => from_f(sext(xb, es) as f64, es),
                        (0b11101, true, 0) => from_f(xb as f64, es),
                        // FRINTN/M/A/X (o2=0), FRINTP/Z/I (o2=1)
                        (0b11000, false, 0) => from_f(x.round_ties_even(), es),
                        (0b11001, false, 0) => from_f(x.floor(), es),
                        (0b11000, true, 0) => from_f(x.round(), es),
                        (0b11001, true, 0) | (0b11001, true, 1) => from_f(x.round_ties_even(), es),
                        (0b11000, false, 1) => from_f(x.ceil(), es),
                        (0b11001, false, 1) => from_f(x.trunc(), es),
                        // FCVTNS/MS/AS/PS (+U), rounding then convert with saturation
                        (0b11010 | 0b11011 | 0b11100, _, 0) | (0b11010, _, 1) => {
                            let y = match (opcode, size >> 1) { (0b11010, 0) => x.round_ties_even(), (0b11011, 0) => x.floor(), (0b11100, 0) => x.round(), _ => x.ceil() };
                            match (u, es) { (false, 32) => (y as i32) as u32 as u64, (false, _) => y as i64 as u64, (true, 32) => y as u32 as u64, _ => y as u64 }
                        }
                        (0b11101, true, 1) => from_f(1.0 / x.sqrt(), es), // FRSQRTE (exact)
                        (0b11101, false, 1) => from_f(1.0 / x, es),       // FRECPE (exact)
                        (0b11011, false, 1) => if es == 32 { (x as i32) as u32 as u64 } else { x as i64 as u64 },
                        (0b11011, true, 1) => if es == 32 { x as u32 as u64 } else { x as u64 },
                        _ => return Err(format!("unimplemented SIMD FP misc {:#010x} at {:#x}", i, pc)),
                    };
                    set_lane(&mut out, k, es, r);
                }
            }
            _ => return Err(format!("unimplemented SIMD misc {:#010x} at {:#x}", i, pc)),
        }
        self.vr[rd] = out;
        Ok(Step::Ok)
    }

    /// ARMv8 Cryptographic Extension: AES, SHA-1, SHA-256.
    fn crypto(&mut self, i: u32, pc: u64) -> R {
        let (rd, rn, rm) = (field(i, 0, 5) as usize, field(i, 5, 5) as usize, field(i, 16, 5) as usize);
        let w = |v: u128, e: usize| (v >> (32 * e)) as u32;
        let pack = |e: [u32; 4]| e.iter().enumerate().fold(0u128, |acc, (k, &x)| acc | (x as u128) << (32 * k));
        let ch = |x: u32, y: u32, z: u32| ((y ^ z) & x) ^ z;
        let maj = |x: u32, y: u32, z: u32| (x & y) | ((x | y) & z);
        let par = |x: u32, y: u32, z: u32| x ^ y ^ z;
        let (d, n, m) = (self.vr[rd], self.vr[rn], self.vr[rm]);
        if i & 0xFFFF_0C00 == 0x4E28_0800 {
            let bytes = |v: u128| v.to_le_bytes();
            let r = match field(i, 12, 5) {
                0b00100 => crate::crypto::aes_round_bytes((d ^ n).to_le_bytes(), false),
                0b00101 => crate::crypto::aes_round_bytes((d ^ n).to_le_bytes(), true),
                0b00110 => crate::crypto::aes_mix_columns(bytes(n), false),
                0b00111 => crate::crypto::aes_mix_columns(bytes(n), true),
                _ => return Err(format!("unimplemented AES {:#010x} at {:#x}", i, pc)),
            };
            self.vr[rd] = u128::from_le_bytes(r);
            return Ok(Step::Ok);
        }
        if i & 0xFF3E_0C00 == 0x5E28_0800 {
            // two-register SHA
            self.vr[rd] = match field(i, 12, 5) {
                0b00000 => w(n, 0).rotate_left(30) as u128, // SHA1H
                0b00001 => {
                    // SHA1SU1
                    let t = d ^ (n >> 32);
                    let mut e = [0u32; 4];
                    for k in 0..3 { e[k] = w(t, k).rotate_left(1); }
                    e[3] = w(t, 3).rotate_left(1) ^ w(t, 0).rotate_left(2);
                    pack(e)
                }
                0b00010 => {
                    // SHA256SU0
                    let t = (d >> 32) | ((w(n, 0) as u128) << 96);
                    let mut e = [0u32; 4];
                    for k in 0..4 {
                        let x = w(t, k);
                        e[k] = (x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3)).wrapping_add(w(d, k));
                    }
                    pack(e)
                }
                _ => return Err(format!("unimplemented SHA {:#010x} at {:#x}", i, pc)),
            };
            return Ok(Step::Ok);
        }
        // three-register SHA
        let op = field(i, 12, 3);
        self.vr[rd] = match op {
            0..=2 => {
                // SHA1C / SHA1P / SHA1M
                let mut x = d;
                let mut y = w(n, 0);
                for e in 0..4 {
                    let (b, c, dd) = (w(x, 1), w(x, 2), w(x, 3));
                    let t = match op { 0 => ch(b, c, dd), 1 => par(b, c, dd), _ => maj(b, c, dd) };
                    y = y.wrapping_add(w(x, 0).rotate_left(5)).wrapping_add(t).wrapping_add(w(m, e));
                    x = (x & !(0xFFFF_FFFFu128 << 32)) | ((b.rotate_left(30) as u128) << 32);
                    let top = w(x, 3);
                    x = (x << 32) | y as u128;
                    y = top;
                }
                x
            }
            3 => ((d >> 64) | (n << 64)) ^ d ^ m, // SHA1SU0
            4 | 5 => {
                // SHA256H (part1) / SHA256H2
                let (mut x, mut y) = if op == 4 { (d, n) } else { (n, d) };
                for e in 0..4 {
                    let chs = ch(w(y, 0), w(y, 1), w(y, 2));
                    let mj = maj(w(x, 0), w(x, 1), w(x, 2));
                    let s1 = { let v = w(y, 0); v.rotate_right(6) ^ v.rotate_right(11) ^ v.rotate_right(25) };
                    let s0 = { let v = w(x, 0); v.rotate_right(2) ^ v.rotate_right(13) ^ v.rotate_right(22) };
                    let t = w(y, 3).wrapping_add(s1).wrapping_add(chs).wrapping_add(w(m, e));
                    let x3 = t.wrapping_add(w(x, 3));
                    let y3 = t.wrapping_add(s0).wrapping_add(mj);
                    x = (x & !(0xFFFF_FFFFu128 << 96)) | ((x3 as u128) << 96);
                    y = (y & !(0xFFFF_FFFFu128 << 96)) | ((y3 as u128) << 96);
                    let (nx, ny) = ((x << 32) | (y >> 96), (y << 32) | (x >> 96));
                    x = nx;
                    y = ny;
                }
                if op == 4 { x } else { y }
            }
            6 => {
                // SHA256SU1
                let t0 = (n >> 32) | ((w(m, 0) as u128) << 96);
                let mut e = [0u32; 4];
                let sig = |x: u32| x.rotate_right(17) ^ x.rotate_right(19) ^ (x >> 10);
                for k in 0..2 { e[k] = sig(w(m, 2 + k)).wrapping_add(w(d, k)).wrapping_add(w(t0, k)); }
                for k in 2..4 { e[k] = sig(e[k - 2]).wrapping_add(w(d, k)).wrapping_add(w(t0, k)); }
                pack(e)
            }
            _ => return Err(format!("unimplemented SHA {:#010x} at {:#x}", i, pc)),
        };
        Ok(Step::Ok)
    }

    /// AdvSIMD scalar two-register misc: FP<->int conversions in SIMD registers, integer compares
    /// against zero, ABS/NEG.
    fn scalar_misc(&mut self, i: u32, pc: u64) -> R {
        let u = bit(i, 29) == 1;
        let size = field(i, 22, 2);
        let opcode = field(i, 12, 5);
        let (rd, rn) = (field(i, 0, 5) as usize, field(i, 5, 5) as usize);
        let a = self.vr[rn];
        let fp = matches!(opcode, 0b11011 | 0b11101 | 0b11010 | 0b11100 | 0b11000 | 0b11001 | 0b01100 | 0b01101 | 0b01110 | 0b11111);
        let (es, r) = if fp {
            let es = if size & 1 == 1 { 64 } else { 32 };
            let xb = lane(a, 0, es);
            let x = to_f(xb, es);
            let sat_s = |v: f64| if es == 32 { (v as i32) as u32 as u64 } else { v as i64 as u64 };
            let sat_u = |v: f64| if es == 32 { v as u32 as u64 } else { v as u64 };
            let r = match (opcode, u, size >> 1) {
                (0b11011, false, 1) => sat_s(x.trunc()),
                (0b11011, true, 1) => sat_u(x.trunc()),
                (0b11010, false, 0) => sat_s(x.round_ties_even()), // FCVTNS
                (0b11010, true, 0) => sat_u(x.round_ties_even()),
                (0b11011, false, 0) => sat_s(x.floor()), // FCVTMS
                (0b11011, true, 0) => sat_u(x.floor()),
                (0b11010, false, 1) => sat_s(x.ceil()), // FCVTPS
                (0b11010, true, 1) => sat_u(x.ceil()),
                (0b11100, false, 0) => sat_s(x.round()), // FCVTAS
                (0b11100, true, 0) => sat_u(x.round()),
                (0b11101, false, 0) => from_f(sext(xb, es) as f64, es), // SCVTF
                (0b11101, true, 0) => from_f(xb as f64, es),            // UCVTF
                (0b11101, false, 1) => from_f(1.0 / x, es),              // FRECPE (approx)
                (0b11111, true, 1) => from_f(1.0 / x.sqrt(), es),        // FRSQRTE (approx)
                (0b01100, u, 1) => { let c = if u { x >= 0.0 } else { x > 0.0 }; if c { all_ones(es) } else { 0 } }
                (0b01101, u, 1) => { let c = if u { x <= 0.0 } else { x == 0.0 }; if c { all_ones(es) } else { 0 } }
                (0b01110, false, 1) => if x < 0.0 { all_ones(es) } else { 0 },
                _ => return Err(format!("unimplemented scalar SIMD misc {:#010x} at {:#x}", i, pc)),
            };
            (es, r)
        } else {
            let es = 8u32 << size;
            let x = lane(a, 0, es);
            let sx = sext(x, es);
            let cmp = |c: bool| if c { all_ones(es) } else { 0 };
            let r = match (opcode, u) {
                (0b01001, false) => cmp(x == 0),
                (0b01000, false) => cmp(sx > 0),
                (0b01000, true) => cmp(sx >= 0),
                (0b01001, true) => cmp(sx <= 0),
                (0b01010, false) => cmp(sx < 0),
                (0b01011, false) => sx.unsigned_abs(),
                (0b01011, true) => (sx as u64).wrapping_neg(),
                _ => return Err(format!("unimplemented scalar SIMD misc {:#010x} at {:#x}", i, pc)),
            };
            (es, r & all_ones(es))
        };
        let _ = es;
        self.vr[rd] = r as u128;
        Ok(Step::Ok)
    }

    fn simd_across(&mut self, i: u32, pc: u64) -> R {
        let q = bit(i, 30) == 1;
        let u = bit(i, 29) == 1;
        let es = 8u32 << field(i, 22, 2);
        let n = (if q { 128 } else { 64 }) / es;
        let a = self.vr[field(i, 5, 5) as usize];
        let vals: Vec<u64> = (0..n).map(|k| lane(a, k, es)).collect();
        let r = match (field(i, 12, 5), u) {
            (0b11011, false) => vals.iter().fold(0u64, |s, &x| s.wrapping_add(x)),
            (0b01010, true) => *vals.iter().max().unwrap(),
            (0b11010, true) => *vals.iter().min().unwrap(),
            (0b01010, false) => vals.iter().map(|&x| sext(x, es)).max().unwrap() as u64,
            (0b11010, false) => vals.iter().map(|&x| sext(x, es)).min().unwrap() as u64,
            _ => return Err(format!("unimplemented SIMD across-lanes {:#010x} at {:#x}", i, pc)),
        };
        self.vset(field(i, 0, 5), es, r & all_ones(es));
        Ok(Step::Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Cpu;
    use crate::mem::Memory;

    // Run raw instruction words (real AArch64 encodings) starting at 0x1000.
    fn run(words: &[u32], setup: impl Fn(&mut Cpu)) -> (Cpu, Memory) {
        let mut mem = Memory::new();
        mem.map(0x1000, 0x1000);
        mem.map(0x8000, 0x1000);
        for (k, w) in words.iter().enumerate() {
            mem.write_n(0x1000 + 4 * k as u64, 4, *w as u64).unwrap();
        }
        let mut cpu = Cpu::new();
        cpu.pc = 0x1000;
        setup(&mut cpu);
        for _ in 0..words.len() {
            cpu.step(&mut mem).unwrap_or_else(|e| panic!("{e}"));
        }
        (cpu, mem)
    }

    #[test]
    fn scalar_double_math() {
        // fmov d0,#1.0 ; fmov d1,#2.0 ; fadd d2,d0,d1 ; fmov x0,d2
        let (c, _) = run(&[0x1E6E1000, 0x1E601001, 0x1E612802, 0x9E660040], |_| {});
        assert_eq!(f64::from_bits(c.x[0]), 3.0);
    }

    #[test]
    fn int_float_conversions() {
        // scvtf d0,x1 ; fmov d1,#2.0 ; fdiv d0,d0,d1 ; fcvtzs x0,d0
        let (c, _) = run(&[0x9E620020, 0x1E601001, 0x1E611800, 0x9E780000], |c| c.x[1] = (-7i64) as u64);
        assert_eq!(c.x[0] as i64, -3);
    }

    #[test]
    fn fcmp_sets_flags() {
        // fmov d0,#1.0 ; fmov d1,#2.0 ; fcmp d0,d1
        let (c, _) = run(&[0x1E6E1000, 0x1E601001, 0x1E612000], |_| {});
        assert!(c.n && !c.z && !c.c);
    }

    #[test]
    fn vector_movi_add_and_q_load_store() {
        // movi v0.16b,#0x41 ; movi v1.16b,#0x01 ; add v2.16b,v0.16b,v1.16b ; str q2,[x1] ; ldr q3,[x1]
        let (c, mut m) = run(&[0x4F02E420, 0x4F00E421, 0x4E218402, 0x3D800022, 0x3DC00023], |c| c.x[1] = 0x8000);
        assert_eq!(c.vr[3], 0x4242_4242_4242_4242_4242_4242_4242_4242u128);
        assert_eq!(m.read_n(0x8008, 8).unwrap(), 0x4242_4242_4242_4242);
    }

    #[test]
    fn three_different_long_ops() {
        // uaddl v23.8h, v22.8b, v22.8b
        let (c, _) = run(&[0x2E3602D7], |c| c.vr[22] = 0x0102_0304_0506_07FF);
        assert_eq!(c.vr[23], 0x0002_0004_0006_0008_000A_000C_000E_01FE);
        // umull v0.8h, v1.8b, v2.8b ; smull v3.4s, v1.4h, v2.4h
        let (c, _) = run(&[0x2E22C020, 0x0E62C023], |c| { c.vr[1] = 0xFFFF_0000_0000_00FF; c.vr[2] = 0x0002_0000_0000_0003; });
        assert_eq!(super::lane(c.vr[0], 0, 16), 0x2FD);
        assert_eq!(super::lane(c.vr[0], 7, 16), 0);
        assert_eq!(super::lane(c.vr[3], 3, 32) as u32, (-2i32) as u32); // -1 * 2
    }

    #[test]
    fn dup_and_umov() {
        // dup v0.4s,w1 ; umov w0,v0.s[3]
        let (c, _) = run(&[0x4E040C20, 0x0E1C3C00], |c| c.x[1] = 0xDEADBEEF);
        assert_eq!(c.x[0], 0xDEADBEEF);
    }

    #[test]
    fn stp_ldp_q_pair() {
        // movi v0.16b,#0x41 ; stp q0,q0,[x1] ; ldp q4,q5,[x1]
        let (c, _) = run(&[0x4F02E420, 0xAD000020, 0xAD401424], |c| c.x[1] = 0x8000);
        assert_eq!(c.vr[4], c.vr[0]);
        assert_eq!(c.vr[5], c.vr[0]);
    }
}

fn src_keep_low(v: u128) -> u128 {
    v & (u64::MAX as u128)
}

/// Half-precision narrowing is not used by games we run yet; placeholder conversion.
fn half_to_f32(_h: u16) -> f32 { 0.0 }
