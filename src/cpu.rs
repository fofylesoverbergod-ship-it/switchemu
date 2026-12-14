// ARM64 (AArch64) interpreter: the integer subset used by typical compiled code.
use crate::mem::Memory;

#[path = "simd.rs"]
mod simd;

pub struct Cpu {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub n: bool,
    pub z: bool,
    pub c: bool,
    pub v: bool,
    pub tpidrro: u64,
    pub cntpct: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    pub tpidr: u64,
    /// exclusive monitor: (address, value(s) seen by LDXR); STXR succeeds only if unchanged
    pub excl: Option<(u64, u64, u64)>,
    pub vr: [u128; 32],
}

#[derive(Debug)]
pub enum Step {
    Ok,
    Svc(u16),
}

fn sext(v: u64, bits: u32) -> i64 {
    ((v << (64 - bits)) as i64) >> (64 - bits)
}

fn bit(i: u32, b: u32) -> u32 {
    (i >> b) & 1
}

fn field(i: u32, lo: u32, len: u32) -> u32 {
    (i >> lo) & ((1u32 << len) - 1)
}

// Decode ARM "bitmask immediate" used by logical-immediate instructions.
fn decode_bitmask(n: u32, imms: u32, immr: u32, is64: bool) -> Option<u64> {
    let combined = (n << 6) | (!imms & 0x3f);
    if combined == 0 {
        return None;
    }
    let len = 31 - combined.leading_zeros();
    let esize = 1u32 << len;
    let levels = esize - 1;
    let s = imms & levels;
    let r = immr & levels;
    if s == levels {
        return None;
    }
    let welem: u64 = if s + 1 == 64 { u64::MAX } else { (1u64 << (s + 1)) - 1 };
    let mask = if esize == 64 { u64::MAX } else { (1u64 << esize) - 1 };
    let rot = if r == 0 { welem } else { ((welem >> r) | (welem << (esize - r))) & mask };
    let mut out = 0u64;
    let width = if is64 { 64 } else { 32 };
    let mut i = 0;
    while i < width {
        out |= rot << i;
        i += esize;
    }
    if !is64 {
        out &= 0xffff_ffff;
    }
    Some(out)
}

impl Cpu {
    pub fn new() -> Self {
        Cpu { x: [0; 31], sp: 0, pc: 0, n: false, z: false, c: false, v: false, tpidrro: 0, cntpct: 0, fpcr: 0, fpsr: 0, tpidr: 0, excl: None, vr: [0; 32] }
    }

    // Register read where 31 = XZR.
    fn r(&self, i: u32) -> u64 {
        if i == 31 { 0 } else { self.x[i as usize] }
    }
    fn w(&mut self, i: u32, v: u64) {
        if i != 31 {
            self.x[i as usize] = v;
        }
    }
    // Register read where 31 = SP.
    fn rsp(&self, i: u32) -> u64 {
        if i == 31 { self.sp } else { self.x[i as usize] }
    }
    fn wsp(&mut self, i: u32, v: u64) {
        if i == 31 { self.sp = v } else { self.x[i as usize] = v }
    }

    fn cond(&self, c: u32) -> bool {
        let r = match c >> 1 {
            0 => self.z,
            1 => self.c,
            2 => self.n,
            3 => self.v,
            4 => self.c && !self.z,
            5 => self.n == self.v,
            6 => self.n == self.v && !self.z,
            _ => true,
        };
        if c & 1 == 1 && c != 15 { !r } else { r }
    }

    fn add_flags(&mut self, a: u64, b: u64, carry: u64, is64: bool) -> u64 {
        if is64 {
            let (s1, c1) = a.overflowing_add(b);
            let (s, c2) = s1.overflowing_add(carry);
            self.n = (s >> 63) & 1 == 1;
            self.z = s == 0;
            self.c = c1 || c2;
            self.v = ((a ^ s) & (b ^ s)) >> 63 & 1 == 1;
            s
        } else {
            let (a, b) = (a as u32 as u64, b as u32 as u64);
            let full = a + b + carry;
            let s = full as u32;
            self.n = s >> 31 == 1;
            self.z = s == 0;
            self.c = full >> 32 != 0;
            self.v = ((a as u32 ^ s) & (b as u32 ^ s)) >> 31 == 1;
            s as u64
        }
    }

    fn shift(v: u64, typ: u32, amt: u32, is64: bool) -> u64 {
        let w = if is64 { 64 } else { 32 };
        let v = if is64 { v } else { v & 0xffff_ffff };
        let amt = amt % w;
        let r = match typ {
            0 => v << amt,
            1 => v >> amt,
            2 => if is64 { ((v as i64) >> amt) as u64 } else { ((v as u32 as i32) >> amt) as u32 as u64 },
            _ => if amt == 0 { v } else if is64 { v.rotate_right(amt) } else { (v as u32).rotate_right(amt) as u64 },
        };
        if is64 { r } else { r & 0xffff_ffff }
    }

    fn extend(v: u64, opt: u32, sh: u32) -> u64 {
        let e = match opt {
            0 => v as u8 as u64,
            1 => v as u16 as u64,
            2 => v as u32 as u64,
            3 => v,
            4 => v as u8 as i8 as i64 as u64,
            5 => v as u16 as i16 as i64 as u64,
            6 => v as u32 as i32 as i64 as u64,
            _ => v,
        };
        e << sh
    }

    pub fn step(&mut self, mem: &mut Memory) -> Result<Step, String> {
        let pc = self.pc;
        let (i, class) = match mem.dcache_get(pc) {
            Some(e) => e,
            None => {
                let i = mem.fetch(pc).map_err(|f| format!("instruction fetch fault at {:#x}", f.0))?;
                let c = classify(i);
                mem.dcache_put(pc, i, c);
                (i, c)
            }
        };
        self.pc = pc + 4;
        let sf = bit(i, 31) == 1;
        let mask = |v: u64| if sf { v } else { v & 0xffff_ffff };
        let rd = field(i, 0, 5);
        let rn = field(i, 5, 5);
        let rm = field(i, 16, 5);
        let mf = |f: crate::mem::Fault| format!("data fault at {:#x} (pc {:#x})", f.0, pc);
        #[allow(unreachable_code)]
        match class {
            0 => {
                return self.simd_ldst(mem, i, pc);
            }
            1 => {
                return self.simd_dp(i, pc);
            }
            2 => {
                // B / BL
                if bit(i, 31) == 1 {
                    self.x[30] = pc + 4;
                }
                self.pc = pc.wrapping_add((sext(field(i, 0, 26) as u64, 26) << 2) as u64);
                return Ok(Step::Ok);
            }
            3 => {
                // B.cond
                if self.cond(field(i, 0, 4)) {
                    self.pc = pc.wrapping_add((sext(field(i, 5, 19) as u64, 19) << 2) as u64);
                }
                return Ok(Step::Ok);
            }
            4 => {
                // CBZ / CBNZ
                let v = mask(self.r(rd));
                if (v == 0) == (bit(i, 24) == 0) {
                    self.pc = pc.wrapping_add((sext(field(i, 5, 19) as u64, 19) << 2) as u64);
                }
                return Ok(Step::Ok);
            }
            5 => {
                // TBZ / TBNZ
                let b = (bit(i, 31) << 5) | field(i, 19, 5);
                let set = (self.r(rd) >> b) & 1 == 1;
                if set == (bit(i, 24) == 1) {
                    self.pc = pc.wrapping_add((sext(field(i, 5, 14) as u64, 14) << 2) as u64);
                }
                return Ok(Step::Ok);
            }
            6 => {
                // BR / BLR / RET
                let target = self.r(rn);
                match field(i, 21, 2) {
                    0 | 2 => {}
                    1 => self.x[30] = pc + 4,
                    _ => return Err(format!("unknown branch-reg {:#010x} at {:#x}", i, pc)),
                }
                self.pc = target;
                return Ok(Step::Ok);
            }
            7 => {
                return Ok(Step::Svc(field(i, 5, 16) as u16));
            }
            8 => {
                return Ok(Step::Ok); // HINT (NOP, BTI, PAC...), barriers
            }
            9 => {
                return Ok(Step::Ok); // SYS: DC/IC cache maintenance, TLBI - no caches in the interpreter
            }
            10 => {
                // MRS / MSR (minimal)
                let sysreg = field(i, 5, 15);
                let read = bit(i, 21) == 1;
                match (sysreg, read) {
                    (0x5E83, true) => self.w(rd, self.tpidrro), // TPIDRRO_EL0
                    (0x5E82, true) => self.w(rd, 0),            // TPIDR_EL0
                    (0x5F00, true) => self.w(rd, 19_200_000),   // CNTFRQ_EL0
                    (0x5F01, true) => self.w(rd, self.cntpct),  // CNTPCT_EL0
                    (0x5F02, true) => self.w(rd, self.cntpct),  // CNTVCT_EL0
                    (_, false) => {}
                    _ => self.w(rd, 0),
                }
                return Ok(Step::Ok);
            }
            11 => {
                // ADR / ADRP
                let imm = sext(((field(i, 5, 19) << 2) | field(i, 29, 2)) as u64, 21);
                let v = if bit(i, 31) == 1 {
                    (pc & !0xFFF).wrapping_add((imm << 12) as u64)
                } else {
                    pc.wrapping_add(imm as u64)
                };
                self.w(rd, v);
                return Ok(Step::Ok);
            }
            12 => {
                // ADD/SUB (immediate)
                let mut imm = field(i, 10, 12) as u64;
                if bit(i, 22) == 1 {
                    imm <<= 12;
                }
                let sub = bit(i, 30) == 1;
                let setf = bit(i, 29) == 1;
                let a = self.rsp(rn);
                let res = if setf {
                    if sub { self.add_flags(a, !imm, 1, sf) } else { self.add_flags(a, imm, 0, sf) }
                } else {
                    mask(if sub { a.wrapping_sub(imm) } else { a.wrapping_add(imm) })
                };
                if setf { self.w(rd, res) } else { self.wsp(rd, res) }
                return Ok(Step::Ok);
            }
            13 => {
                // Logical (immediate)
                let imm = decode_bitmask(bit(i, 22), field(i, 10, 6), field(i, 16, 6), sf)
                    .ok_or_else(|| format!("bad bitmask imm at {:#x}", pc))?;
                let a = self.r(rn);
                let res = mask(match field(i, 29, 2) {
                    0 | 3 => a & imm,
                    1 => a | imm,
                    _ => a ^ imm,
                });
                if field(i, 29, 2) == 3 {
                    self.set_nz(res, sf);
                    self.w(rd, res);
                } else {
                    self.wsp(rd, res);
                }
                return Ok(Step::Ok);
            }
            14 => {
                // MOVN / MOVZ / MOVK
                let hw = field(i, 21, 2) * 16;
                let imm = (field(i, 5, 16) as u64) << hw;
                let v = match field(i, 29, 2) {
                    0 => !imm,
                    2 => imm,
                    3 => (self.r(rd) & !(0xFFFFu64 << hw)) | imm,
                    _ => return Err(format!("bad move-wide at {:#x}", pc)),
                };
                self.w(rd, mask(v));
                return Ok(Step::Ok);
            }
            15 => {
                // SBFM / BFM / UBFM (covers LSL/LSR/ASR imm, SXTW, UXTB, etc.)
                let immr = field(i, 16, 6);
                let imms = field(i, 10, 6);
                let w = if sf { 64 } else { 32 };
                let src = mask(self.r(rn));
                let opc = field(i, 29, 2);
                let res = if imms >= immr {
                    let len = imms - immr + 1;
                    let f = (src >> immr) & if len == 64 { u64::MAX } else { (1u64 << len) - 1 };
                    match opc {
                        0 => sext(f, len) as u64,
                        1 => (mask(self.r(rd)) & !(if len == 64 { u64::MAX } else { (1u64 << len) - 1 })) | f,
                        _ => f,
                    }
                } else {
                    let len = imms + 1;
                    let sh = w - immr;
                    let f = src & ((1u64 << len) - 1);
                    match opc {
                        0 => (sext(f, len) as u64) << sh,
                        1 => (mask(self.r(rd)) & !(((1u64 << len) - 1) << sh)) | (f << sh),
                        _ => f << sh,
                    }
                };
                self.w(rd, mask(res));
                return Ok(Step::Ok);
            }
            16 => {
                // EXTR (ROR immediate when Rn == Rm)
                let lsb = field(i, 10, 6);
                let res = if sf {
                    let v = ((self.r(rn) as u128) << 64) | self.r(rm) as u128;
                    (v >> lsb) as u64
                } else {
                    let v = ((self.r(rn) as u32 as u64) << 32) | self.r(rm) as u32 as u64;
                    (v >> lsb) as u32 as u64
                };
                self.w(rd, res);
                return Ok(Step::Ok);
            }
            17 => {
                // Logical (shifted register)
                let b = Self::shift(self.r(rm), field(i, 22, 2), field(i, 10, 6), sf);
                let b = if bit(i, 21) == 1 { !b } else { b };
                let a = self.r(rn);
                let res = mask(match field(i, 29, 2) {
                    0 | 3 => a & b,
                    1 => a | b,
                    _ => a ^ b,
                });
                if field(i, 29, 2) == 3 {
                    self.set_nz(res, sf);
                }
                self.w(rd, res);
                return Ok(Step::Ok);
            }
            18 => {
                // ADD/SUB shifted or extended register
                let ext = bit(i, 21) == 1;
                let (a, b) = if ext {
                    (self.rsp(rn), Self::extend(self.r(rm), field(i, 13, 3), field(i, 10, 3)))
                } else {
                    (self.r(rn), Self::shift(self.r(rm), field(i, 22, 2), field(i, 10, 6), sf))
                };
                let sub = bit(i, 30) == 1;
                let setf = bit(i, 29) == 1;
                let res = if setf {
                    if sub { self.add_flags(a, !b, 1, sf) } else { self.add_flags(a, b, 0, sf) }
                } else {
                    mask(if sub { a.wrapping_sub(b) } else { a.wrapping_add(b) })
                };
                if ext && !setf { self.wsp(rd, res) } else { self.w(rd, res) }
                return Ok(Step::Ok);
            }
            28 => {
                // ADC / ADCS / SBC / SBCS
                let a = self.r(rn);
                let b = if bit(i, 30) == 1 { !self.r(rm) } else { self.r(rm) };
                let carry = self.c as u64;
                let res = if bit(i, 29) == 1 {
                    self.add_flags(a, b, carry, sf)
                } else {
                    mask(a.wrapping_add(b).wrapping_add(carry))
                };
                self.w(rd, mask(res));
                return Ok(Step::Ok);
            }
            19 => {
                // CSEL / CSINC / CSINV / CSNEG
                let res = if self.cond(field(i, 12, 4)) {
                    self.r(rn)
                } else {
                    let b = self.r(rm);
                    match (bit(i, 30), field(i, 10, 2)) {
                        (0, 0) => b,
                        (0, 1) => b.wrapping_add(1),
                        (1, 0) => !b,
                        (1, 1) => (b as i64).wrapping_neg() as u64,
                        _ => return Err(format!("bad csel at {:#x}", pc)),
                    }
                };
                self.w(rd, mask(res));
                return Ok(Step::Ok);
            }
            20 => {
                // CCMP / CCMN (register or immediate)
                let imm_form = bit(i, 11) == 1;
                let b = if imm_form { rm as u64 } else { self.r(rm) };
                if self.cond(field(i, 12, 4)) {
                    let a = self.r(rn);
                    if bit(i, 30) == 1 { self.add_flags(a, !b, 1, sf); } else { self.add_flags(a, b, 0, sf); }
                } else {
                    let nzcv = field(i, 0, 4);
                    self.n = nzcv & 8 != 0;
                    self.z = nzcv & 4 != 0;
                    self.c = nzcv & 2 != 0;
                    self.v = nzcv & 1 != 0;
                }
                return Ok(Step::Ok);
            }
            21 => {
                // MADD / MSUB / SMULH / UMULH / SMADDL / UMADDL
                let op = field(i, 21, 3);
                let ra = field(i, 10, 5);
                let o0 = bit(i, 15);
                let (a, b, acc) = (self.r(rn), self.r(rm), self.r(ra));
                let res = match op {
                    0 => { let p = a.wrapping_mul(b); if o0 == 0 { acc.wrapping_add(p) } else { acc.wrapping_sub(p) } }
                    1 => { let p = (a as i32 as i64).wrapping_mul(b as i32 as i64) as u64; if o0 == 0 { acc.wrapping_add(p) } else { acc.wrapping_sub(p) } }
                    5 => { let p = (a as u32 as u64).wrapping_mul(b as u32 as u64); if o0 == 0 { acc.wrapping_add(p) } else { acc.wrapping_sub(p) } }
                    2 => (((a as i64 as i128) * (b as i64 as i128)) >> 64) as u64,
                    6 => (((a as u128) * (b as u128)) >> 64) as u64,
                    _ => return Err(format!("unknown mul {:#010x} at {:#x}", i, pc)),
                };
                self.w(rd, mask(res));
                return Ok(Step::Ok);
            }
            22 => {
                // 2-source: UDIV/SDIV/LSLV/LSRV/ASRV/RORV
                let a = mask(self.r(rn));
                let b = mask(self.r(rm));
                let res = match field(i, 10, 6) {
                    2 => if b == 0 { 0 } else { a / b },
                    3 => if b == 0 { 0 } else if sf { (a as i64).wrapping_div(b as i64) as u64 } else { (a as u32 as i32).wrapping_div(b as u32 as i32) as u32 as u64 },
                    8..=11 => Self::shift(a, field(i, 10, 2), b as u32, sf),
                    // CRC32B/H/W/X (0x10..0x13) and CRC32CB/CH/CW/CX (0x14..0x17): reflected, no inversion
                    op @ 0x10..=0x17 => {
                        let poly: u32 = if op & 4 != 0 { 0x82F6_3B78 } else { 0xEDB8_8320 };
                        let bits = 8u32 << (op & 3);
                        let data = self.r(rm) & if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
                        let mut crc = (self.r(rn) as u32) as u64 ^ data;
                        for _ in 0..bits {
                            crc = if crc & 1 != 0 { (crc >> 1) ^ poly as u64 } else { crc >> 1 };
                        }
                        crc as u32 as u64
                    }
                    _ => return Err(format!("unknown 2-source {:#010x} at {:#x}", i, pc)),
                };
                self.w(rd, mask(res));
                return Ok(Step::Ok);
            }
            23 => {
                // 1-source: RBIT/REV/CLZ
                let a = mask(self.r(rn));
                let res = match field(i, 10, 6) {
                    0 => if sf { a.reverse_bits() } else { (a as u32).reverse_bits() as u64 },
                    2 if !sf => (a as u32).swap_bytes() as u64,
                    3 if sf => a.swap_bytes(),
                    4 => if sf { a.leading_zeros() as u64 } else { (a as u32).leading_zeros() as u64 },
                    1 => ((a & 0x00FF_00FF_00FF_00FF) << 8) | ((a >> 8) & 0x00FF_00FF_00FF_00FF), // REV16
                    2 if sf => ((a as u32).swap_bytes() as u64) | (((a >> 32) as u32).swap_bytes() as u64) << 32, // REV32
                    5 => { // CLS
                        let w = if sf { 64 } else { 32 };
                        let x = if sf { a } else { a << 32 };
                        let ones = if (x as i64) < 0 { (!x).leading_zeros() } else { x.leading_zeros() };
                        (ones.min(w) - 1) as u64
                    }
                    _ => return Err(format!("unknown 1-source {:#010x} at {:#x}", i, pc)),
                };
                self.w(rd, res);
                return Ok(Step::Ok);
            }
            24 => {
                // Load/store exclusive & acquire/release (LDXR/STXR/LDAXR/STLXR/LDAR/STLR, pairs).
                // Exclusive stores succeed only if the location still holds what LDXR saw and this
                // thread was not switched out in between (the scheduler clears the monitor).
                let size = 1usize << field(i, 30, 2);
                let load = bit(i, 22) == 1;
                let pair = bit(i, 21) == 1 && bit(i, 23) == 0;
                let exclusive = bit(i, 23) == 0;
                let rs = field(i, 16, 5);
                let rt2 = field(i, 10, 5);
                let addr = self.rsp(rn);
                let esz = if pair { if size == 8 { 8 } else { 4 } } else { size };
                let esz = if pair && field(i, 30, 2) == 2 { 4 } else { esz };
                if load {
                    let v = mem.read_n(addr, esz).map_err(mf)?;
                    let mut v2 = 0;
                    if pair {
                        v2 = mem.read_n(addr + esz as u64, esz).map_err(mf)?;
                    }
                    self.w(rd, v);
                    if pair { self.w(rt2, v2); }
                    if exclusive { self.excl = Some((addr, v, v2)); }
                } else {
                    if exclusive {
                        let ok = match self.excl.take() {
                            Some((a, v, v2)) if a == addr => {
                                mem.read_n(addr, esz).map_err(mf)? == v
                                    && (!pair || mem.read_n(addr + esz as u64, esz).map_err(mf)? == v2)
                            }
                            _ => false,
                        };
                        if !ok {
                            self.w(rs, 1);
                            return Ok(Step::Ok);
                        }
                    }
                    mem.write_n(addr, esz, self.r(rd)).map_err(mf)?;
                    if pair {
                        mem.write_n(addr + esz as u64, esz, self.r(rt2)).map_err(mf)?;
                    }
                    if exclusive {
                        self.w(rs, 0);
                    }
                }
                return Ok(Step::Ok);
            }
            25 => {
                // LDP / STP (integer)
                let is64 = bit(i, 31) == 1;
                let size = if is64 { 8 } else { 4 };
                let imm = sext(field(i, 15, 7) as u64, 7) * size as i64;
                let rt2 = field(i, 10, 5);
                let mode = field(i, 23, 2); // 1 post, 2 offset, 3 pre
                let load = bit(i, 22) == 1;
                let base = self.rsp(rn);
                let addr = if mode == 1 { base } else { base.wrapping_add(imm as u64) };
                if load {
                    let a = mem.read_n(addr, size).map_err(mf)?;
                    let b = mem.read_n(addr + size as u64, size).map_err(mf)?;
                    let (a, b) = if bit(i, 30) == 1 && !is64 {
                        (a as u32 as i32 as i64 as u64, b as u32 as i32 as i64 as u64)
                    } else {
                        (a, b)
                    };
                    self.w(rd, a);
                    self.w(rt2, b);
                } else {
                    mem.write_n(addr, size, self.r(rd)).map_err(mf)?;
                    mem.write_n(addr + size as u64, size, self.r(rt2)).map_err(mf)?;
                }
                if mode == 1 || mode == 3 {
                    self.wsp(rn, base.wrapping_add(imm as u64));
                }
                return Ok(Step::Ok);
            }
            26 => {
                // LDR (literal)
                let addr = pc.wrapping_add((sext(field(i, 5, 19) as u64, 19) << 2) as u64);
                let v = match field(i, 30, 2) {
                    0 => mem.read_n(addr, 4).map_err(mf)?,
                    1 => mem.read_n(addr, 8).map_err(mf)?,
                    2 => mem.read_n(addr, 4).map_err(mf)? as u32 as i32 as i64 as u64,
                    _ => return Ok(Step::Ok), // PRFM
                };
                self.w(rd, v);
                return Ok(Step::Ok);
            }
            27 => {
                if bit(i, 26) == 1 {
                    return Err(format!("SIMD/FP load/store not implemented yet: {:#010x} at {:#x}", i, pc));
                }
                let size = 1usize << field(i, 30, 2);
                let opc = field(i, 22, 2);
                let base = self.rsp(rn);
                let (addr, wb) = if bit(i, 24) == 1 {
                    (base.wrapping_add((field(i, 10, 12) as u64) * size as u64), None)
                } else if bit(i, 21) == 1 && field(i, 10, 2) == 2 {
                    // register offset
                    let s = if bit(i, 12) == 1 { size.trailing_zeros() } else { 0 };
                    (base.wrapping_add(Self::extend(self.r(rm), field(i, 13, 3), s)), None)
                } else {
                    let imm = sext(field(i, 12, 9) as u64, 9) as u64;
                    match field(i, 10, 2) {
                        0 => (base.wrapping_add(imm), None),           // unscaled
                        1 => (base, Some(base.wrapping_add(imm))),     // post
                        3 => (base.wrapping_add(imm), Some(base.wrapping_add(imm))), // pre
                        _ => return Err(format!("unpriv ld/st {:#010x} at {:#x}", i, pc)),
                    }
                };
                match opc {
                    0 => mem.write_n(addr, size, self.r(rd)).map_err(mf)?,
                    1 => { let v = mem.read_n(addr, size).map_err(mf)?; self.w(rd, v); }
                    _ => {
                        if size == 8 {
                            // PRFM
                        } else {
                            let v = sext(mem.read_n(addr, size).map_err(mf)?, size as u32 * 8) as u64;
                            self.w(rd, if opc == 3 { v & 0xffff_ffff } else { v });
                        }
                    }
                }
                if let Some(n) = wb {
                    self.wsp(rn, n);
                }
                return Ok(Step::Ok);
            }
            _ => {}
        }
        Err(format!("unimplemented instruction {:#010x} at pc {:#x}", i, pc))
    }

    fn set_nz(&mut self, r: u64, sf: bool) {
        self.n = if sf { r >> 63 == 1 } else { (r >> 31) & 1 == 1 };
        self.z = r == 0;
        self.c = false;
        self.v = false;
    }
}


/// Decode class of an instruction (index of the handler in Cpu::step). Cached per address.
pub fn classify(i: u32) -> u8 {
    if i & 0x0A00_0000 == 0x0800_0000 && bit(i, 26) == 1 { return 0; }
    if i & 0x0E00_0000 == 0x0E00_0000 { return 1; }
    if i & 0x7C00_0000 == 0x1400_0000 { return 2; }
    if i & 0xFF00_0010 == 0x5400_0000 { return 3; }
    if i & 0x7E00_0000 == 0x3400_0000 { return 4; }
    if i & 0x7E00_0000 == 0x3600_0000 { return 5; }
    if i & 0xFE1F_FC1F == 0xD61F_0000 { return 6; }
    if i & 0xFFE0_001F == 0xD400_0001 { return 7; }
    if i & 0xFFFF_F01F == 0xD503_201F || i & 0xFFFF_F01F == 0xD503_301F { return 8; }
    if i & 0xFFF8_0000 == 0xD508_0000 { return 9; }
    if i & 0xFFF0_0000 == 0xD530_0000 || i & 0xFFF0_0000 == 0xD510_0000 { return 10; }
    if i & 0x1F00_0000 == 0x1000_0000 { return 11; }
    if i & 0x1F00_0000 == 0x1100_0000 { return 12; }
    if i & 0x1F80_0000 == 0x1200_0000 { return 13; }
    if i & 0x1F80_0000 == 0x1280_0000 { return 14; }
    if i & 0x1F80_0000 == 0x1300_0000 { return 15; }
    if i & 0x7FA0_0000 == 0x1380_0000 { return 16; }
    if i & 0x1F00_0000 == 0x0A00_0000 { return 17; }
    if i & 0x1F20_0000 == 0x0B00_0000 || i & 0x1F20_0000 == 0x0B20_0000 { return 18; }
    if i & 0x1FE0_FC00 == 0x1A00_0000 { return 28; }
    if i & 0x1FE0_0000 == 0x1A80_0000 { return 19; }
    if i & 0x1FE0_0410 == 0x1A40_0000 { return 20; }
    if i & 0x1F00_0000 == 0x1B00_0000 { return 21; }
    if i & 0x5FE0_0000 == 0x1AC0_0000 { return 22; }
    if i & 0x5FE0_0000 == 0x5AC0_0000 { return 23; }
    if i & 0x3F00_0000 == 0x0800_0000 { return 24; }
    if i & 0x3A00_0000 == 0x2800_0000 { return 25; }
    if i & 0x3B00_0000 == 0x1800_0000 { return 26; }
    if i & 0x3B00_0000 == 0x3800_0000 || i & 0x3B00_0000 == 0x3900_0000 { return 27; }
    0xFF
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bitmask() {
        assert_eq!(decode_bitmask(1, 0b000111, 0, true), Some(0xff));
        assert_eq!(decode_bitmask(0, 0b111100, 0, false), Some(0x5555_5555));
    }
}
