//! Maxwell (SM 5.x) shader interpreter: runs vertex and fragment programs on the CPU.
//! Covers the instructions simple GLSL compiles to (attribute I/O, moves, float ALU, MUFU).

/// One shader invocation's state.
pub struct Thread {
    pub r: [u32; 256],
    pub pred: [bool; 8],
    /// Input attribute space (byte address / 4): position at 0x70, generic i at 0x80 + 16*i.
    pub attr_in: [f32; 0x100],
    pub attr_out: [f32; 0x100],
    pub killed: bool,
    /// Special inputs: vertex id, instance id.
    pub vertex_id: u32,
    pub instance_id: u32,
}

/// Interpolation inputs for fragment shaders: barycentric weights in screen space and,
/// per vertex, attribute values already divided by w (index 0x7C holds 1/w).
pub struct Interp<'a> {
    pub bary: [f32; 3],
    pub vary: [&'a [f32; 0x100]; 3],
    pub frag_xy: (f32, f32),
}

pub struct Program {
    pub code: Vec<u64>, // instructions after the 0x50-byte header, including scheduling words
}

/// Constant buffer reader: (index, byte offset) -> word.
pub trait Cbuf {
    fn read(&mut self, idx: u32, off: u32) -> u32;
    /// Texture handle stored in the bound texture constant buffer at byte offset `off`.
    fn tex_handle(&mut self, off: u32) -> u32;
    fn sample(&mut self, handle: u32, u: f32, v: f32) -> [f32; 4];
}

thread_local! { pub static TRACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn f(v: u32) -> f32 { f32::from_bits(v) }
fn u(v: f32) -> u32 { v.to_bits() }
fn bits(i: u64, lo: u32, n: u32) -> u32 { ((i >> lo) & ((1u64 << n) - 1)) as u32 }

impl Thread {
    pub fn new() -> Self {
        Thread { r: [0; 256], pred: [false, false, false, false, false, false, false, true], attr_in: [0.0; 0x100], attr_out: [0.0; 0x100], killed: false, vertex_id: 0, instance_id: 0 }
    }
    fn get(&self, n: u32) -> u32 { if n == 255 { 0 } else { self.r[n as usize] } }
    fn set(&mut self, n: u32, v: u32) { if n != 255 { self.r[n as usize] = v; } }
}

/// Runs the program to EXIT. Returns the number of instructions executed, or an error for an
/// unknown instruction (reported once by the caller).
pub fn run(p: &Program, t: &mut Thread, ip: Option<&Interp>, cb: &mut dyn Cbuf) -> Result<u64, String> {
    let mut pc = 0usize;
    // SSY/PBK/PCNT reconvergence stacks for a single (non-divergent) thread
    let mut ssy: Vec<usize> = Vec::new();
    let mut pbk: Vec<usize> = Vec::new();
    let mut pcnt: Vec<usize> = Vec::new();
    let mut n = 0u64;
    while pc < p.code.len() {
        if pc % 4 == 0 { pc += 1; continue; } // scheduling control word
        let i = p.code[pc];
        pc += 1;
        n += 1;
        if n > 100_000 { return Err("shader runaway".into()); }
        // predicate guard: bits 16-19 (bit 19 = negate, 7 = PT)
        let pg = bits(i, 16, 3) as usize;
        let pneg = bits(i, 19, 1) == 1;
        // SSY/PBK/PCNT are never predicated (their predicate field is zero)
        let push = matches!((i >> 52) as u32, 0xE29 | 0xE2A | 0xE2B);
        if !push && t.pred[pg] == pneg { continue; }
        let d = bits(i, 0, 8);
        let a = bits(i, 8, 8);
        if TRACE.with(|c| c.get()) {
            eprintln!("  pc {:3} {:016x} p{}{} r{}={:#x} r{}={:#x} preds {:?}", pc - 1, i, if pneg {"!"} else {""}, pg, a, t.get(a), d, t.get(d), &t.pred[..4]);
        }
        let op16 = (i >> 48) as u32;
        // 0x38xx/0x39xx immediate ALU forms: bit 56 is the immediate's sign, not part of the opcode
        let op16 = if op16 >> 9 == 0x1C { op16 & !0x100 } else { op16 };
        // operand B for the "register / cbuf / immediate" ALU forms
        let form = op16 >> 12; // 0x5 reg, 0x4 cbuf, 0x3 imm (0x38/0x39)
        let opb = |t: &Thread, cb: &mut dyn Cbuf| -> u32 {
            match form {
                0x5 => t.get(bits(i, 20, 8)),
                0x4 => cb.read(bits(i, 34, 5), bits(i, 20, 14) * 4),
                _ => {
                    // 19-bit float immediate (top bits) + sign at bit 56
                    (bits(i, 20, 19) << 12) | (bits(i, 56, 1) << 31)
                }
            }
        };
        let neg = |v: f32, b: bool| if b { -v } else { v };
        let absf = |v: f32, b: bool| if b { v.abs() } else { v };
        let sat = |v: f32, b: bool| if b { v.clamp(0.0, 1.0) } else { v };
        match op16 >> 3 {
            // EXIT
            x if x == 0xE300 >> 3 => return Ok(n),
            // NOP, DEPBAR, MEMBAR, BAR
            x if x == 0x50B0 >> 3 || x == 0xF0F0 >> 3 || x == 0xEF98 >> 3 || x == 0xF0A8 >> 3 => {}
            // SSY / PBK / PCNT: push the reconvergence / break / continue target
            x if x == 0xE290 >> 3 || x == 0xE2A0 >> 3 || x == 0xE2B0 >> 3 => {
                let off = ((bits(i, 20, 24) as i32) << 8) >> 8;
                let target = (pc as i64 + (off / 8) as i64) as usize;
                match x { _ if x == 0xE290 >> 3 => ssy.push(target), _ if x == 0xE2A0 >> 3 => pbk.push(target), _ => pcnt.push(target) }
            }
            // SYNC / BRK / CONT: jump to the pushed target
            x if x == 0xF0F8 >> 3 => { match ssy.pop() { Some(t2) => pc = t2, None => return Ok(n) } }
            x if x == 0xE340 >> 3 => { match pbk.pop() { Some(t2) => pc = t2, None => return Ok(n) } }
            x if x == 0xE350 >> 3 => { match pcnt.last() { Some(&t2) => pc = t2, None => return Ok(n) } }
            // KIL (discard)
            x if x == 0xE330 >> 3 => { t.killed = true; return Ok(n); }
            // BRA (relative, unconditional on CC)
            x if x == 0xE240 >> 3 => {
                let off = ((bits(i, 20, 24) as i32) << 8) >> 8;
                let target = (pc as i64 + (off / 8) as i64) as usize;
                if target == pc - 1 { return Ok(n); } // self-loop at end of program
                pc = target;
            }
            // ALD: load attributes (gpr8 + imm offset), size+1 words
            x if x == 0xEFD8 >> 3 => {
                let base = (t.get(a) + bits(i, 20, 10)) / 4;
                let cnt = bits(i, 47, 2) + 1;
                for k in 0..cnt {
                    let idx = (base + k) as usize;
                    let v = match idx {
                        0xBF => t.vertex_id,
                        0xBE => t.instance_id,
                        _ if idx < 0x100 => u(t.attr_in[idx]),
                        _ => 0,
                    };
                    t.set(d + k, v);
                }
            }
            // AST: store output attributes
            x if x == 0xEFF0 >> 3 => {
                let base = (t.get(a) + bits(i, 20, 10)) / 4;
                let cnt = bits(i, 47, 2) + 1;
                for k in 0..cnt {
                    let idx = (base + k) as usize;
                    if idx < 0x100 { t.attr_out[idx] = f(t.get(d + k)); }
                }
            }
            // IPA: interpolate input attribute
            x if x >> 5 == 0xE000 >> 8 => {
                let addr = (bits(i, 28, 10) / 4) as usize;
                let mode = bits(i, 54, 2);
                let v = match ip {
                    Some(ip) => match addr {
                        0x1C => ip.frag_xy.0,
                        0x1D => ip.frag_xy.1,
                        _ if addr < 0x100 => ip.bary[0] * ip.vary[0][addr] + ip.bary[1] * ip.vary[1][addr] + ip.bary[2] * ip.vary[2][addr],
                        _ => 0.0,
                    },
                    None => 0.0,
                };
                let v = if mode == 1 || mode == 3 { v * f(t.get(bits(i, 20, 8))) } else { v };
                t.set(d, u(sat(v, bits(i, 51, 1) == 1)));
            }
            // MUFU
            x if x == 0x5080 >> 3 => {
                let s = absf(f(t.get(a)), bits(i, 46, 1) == 1);
                let s = neg(s, bits(i, 48, 1) == 1);
                let r = match bits(i, 20, 4) {
                    0 => s.cos(),
                    1 => s.sin(),
                    2 => s.exp2(),
                    3 => s.log2(),
                    4 => 1.0 / s,
                    5 => 1.0 / s.sqrt(),
                    8 => s.sqrt(),
                    _ => s,
                };
                t.set(d, u(sat(r, bits(i, 50, 1) == 1)));
            }
            // MOV32I
            x if x >> 1 == 0x0100 >> 4 => t.set(d, bits(i, 20, 32)),
            // MOV reg / cbuf / imm
            x if x == 0x5C98 >> 3 || x == 0x4C98 >> 3 || x == 0x3898 >> 3 => {
                let v = match form { 0x3 => bits(i, 20, 19) | (bits(i, 56, 1) << 19), _ => opb(t, cb) };
                t.set(d, v);
            }
            // FMUL
            x if x == 0x5C68 >> 3 || x == 0x4C68 >> 3 || x == 0x3868 >> 3 => {
                let b = neg(f(opb(t, cb)), bits(i, 48, 1) == 1);
                t.set(d, u(sat(f(t.get(a)) * b, bits(i, 50, 1) == 1)));
            }
            // FADD
            x if x == 0x5C58 >> 3 || x == 0x4C58 >> 3 || x == 0x3858 >> 3 => {
                let av = neg(absf(f(t.get(a)), bits(i, 46, 1) == 1), bits(i, 48, 1) == 1);
                let bv = neg(absf(f(opb(t, cb)), bits(i, 49, 1) == 1), bits(i, 45, 1) == 1);
                t.set(d, u(sat(av + bv, bits(i, 50, 1) == 1)));
            }
            // FFMA reg / cbuf / imm: d = a*b + c (c = gpr39)
            x if x >> 4 == 0x5980 >> 7 || x >> 4 == 0x4980 >> 7 || x >> 4 == 0x3280 >> 7 => {
                let b = neg(f(opb(t, cb)), bits(i, 48, 1) == 1);
                let c = neg(f(t.get(bits(i, 39, 8))), bits(i, 49, 1) == 1);
                t.set(d, u(sat(f(t.get(a)).mul_add(b, c), bits(i, 50, 1) == 1)));
            }
            // FMUL32I / FADD32I
            x if x >> 5 == 0x1E00 >> 8 => t.set(d, u(f(t.get(a)) * f(bits(i, 20, 32)))),
            x if x >> 7 == 0x0800 >> 10 => t.set(d, u(f(t.get(a)) + f(bits(i, 20, 32)))),
            // FFMA32I: d = a*imm + d
            x if x >> 7 == 0x0C00 >> 10 => {
                let c = f(t.get(d));
                t.set(d, u(f(t.get(a)).mul_add(f(bits(i, 20, 32)), c)));
            }
            // LDC: d = c[idx][gpr8 + imm]
            x if x == 0xEF90 >> 3 => {
                let off = t.get(a).wrapping_add(((bits(i, 20, 16) as i16) as i32) as u32);
                let v = cb.read(bits(i, 36, 5), off);
                t.set(d, v);
            }
            // TEXS: 2D sample, coords gpr8 (+ gpr20), results to gpr0.. and gpr28..
            _ if op16 & 0xF600 == 0xD000 => {
                let dst1 = bits(i, 28, 8);
                let handle = cb.tex_handle(bits(i, 36, 13) * 4);
                let (u0, v0) = (f(t.get(a)), f(t.get(bits(i, 20, 8))));
                let texel = cb.sample(handle, u0, v0);
                let sel = bits(i, 50, 3) as usize;
                let lut: [u32; 8] = match (d != 255, dst1 != 255) {
                    (true, true) => [0x7, 0xb, 0xd, 0xe, 0xf, 0, 0, 0],
                    _ => [0x1, 0x2, 0x4, 0x8, 0x3, 0x9, 0xa, 0xc],
                };
                let mask = lut[sel];
                let vals: Vec<u32> = (0..4).filter(|c| mask >> c & 1 == 1).map(|c| u(texel[c])).collect();
                for (k, v) in vals.iter().enumerate() {
                    if k < 2 { if d != 255 { t.set(d + k as u32, *v); } }
                    else if dst1 != 255 { t.set(dst1 + (k - 2) as u32, *v); }
                    else if d != 255 { t.set(d + k as u32, *v); }
                }
            }
            _ => {
                if !int_op(i, op16, t, cb, d, a)? {
                    return Err(format!("unknown shader instruction {i:016x} at {}", pc - 1));
                }
            }
            #[allow(unreachable_patterns)]
            _ => return Err(format!("unknown shader instruction {i:016x} at {}", pc - 1)),
        }
    }
    Ok(n)
}

/// Integer, predicate and conversion instructions. Returns Ok(false) if `i` is not one of them.
fn int_op(i: u64, op16: u32, t: &mut Thread, cb: &mut dyn Cbuf, d: u32, a: u32) -> Result<bool, String> {
    let form = op16 >> 12; // 5 reg, 4 cbuf, 3 imm
    let base = match form { 0x5 | 0x4 => op16 & 0x0FF8, 0x3 => op16 & 0x0EF8, _ => 0xFFFF };
    // set-predicate / set families keep condition bits in the low opcode nibble
    let base = match base & 0x0FF0 { 0x0B60 | 0x0660 | 0x0BB0 | 0x06B0 | 0x0B50 | 0x0650 => base & 0x0FF0, _ => base };
    // integer operand B: register, constant buffer or sign-extended 20-bit immediate
    let ib = |t: &Thread, cb: &mut dyn Cbuf| -> u32 {
        match form {
            0x5 => t.get(bits(i, 20, 8)),
            0x4 => cb.read(bits(i, 34, 5), bits(i, 20, 14) * 4),
            _ => (((bits(i, 20, 19) | bits(i, 56, 1) << 19) << 12) as i32 >> 12) as u32,
        }
    };
    let fb = |t: &Thread, cb: &mut dyn Cbuf| -> f32 {
        match form { 0x3 => f((bits(i, 20, 19) << 12) | (bits(i, 56, 1) << 31)), _ => f(ib(t, cb)) }
    };
    let av = t.get(a);
    let c39 = t.get(bits(i, 39, 8));
    let p39 = { let p = t.pred[bits(i, 39, 3) as usize]; if bits(i, 42, 1) == 1 { !p } else { p } };
    let setp = |t: &mut Thread, r: bool| {
        // combine with pred39 (op bits 45-46), write pred3 (bits 3-5) and its inverse... pred0 (bits 0-2)
        let comb = |x: bool| match bits(i, 45, 2) { 0 => x && p39, 1 => x || p39, _ => x ^ p39 };
        let (p3, p0) = (bits(i, 3, 3) as usize, bits(i, 0, 3) as usize);
        let v3 = comb(r);
        let v0 = comb(!r);
        if p3 != 7 { t.pred[p3] = v3; }
        if p0 != 7 { t.pred[p0] = v0; }
    };
    let icmp = |cond: u32, x: u32, y: u32, signed: bool| -> bool {
        let (o, e) = if signed { ((x as i32).cmp(&(y as i32)), x == y) } else { (x.cmp(&y), x == y) };
        use std::cmp::Ordering::*;
        match cond { 0 => false, 1 => o == Less, 2 => e, 3 => o != Greater, 4 => o == Greater, 5 => !e, 6 => o != Less, _ => true }
    };
    let fcmp = |cond: u32, x: f32, y: f32| -> bool {
        let un = x.is_nan() || y.is_nan();
        match cond {
            0 => false, 1 => x < y, 2 => x == y, 3 => x <= y, 4 => x > y, 5 => !un && x != y, 6 => x >= y,
            7 => !un, 8 => un, 9 => un || x < y, 10 => un || x == y, 11 => un || x <= y, 12 => un || x > y,
            13 => un || x != y, 14 => un || x >= y, _ => true,
        }
    };
    match base {
        0x0C48 | 0x0848 => { // SHL
            let sh = ib(t, cb) & 0xFF;
            t.set(d, if sh >= 32 { 0 } else { av << sh });
        }
        0x0C28 | 0x0828 => { // SHR (bit 48 signed)
            let sh = (ib(t, cb) & 0xFF).min(32);
            let r = if bits(i, 48, 1) == 1 { ((av as i32) >> sh.min(31)) as u32 } else if sh >= 32 { 0 } else { av >> sh };
            t.set(d, r);
        }
        0x0C10 | 0x0810 => { // IADD
            let mut x = av; let mut y = ib(t, cb);
            if bits(i, 49, 1) == 1 { x = x.wrapping_neg(); }
            if bits(i, 48, 1) == 1 { y = y.wrapping_neg(); }
            t.set(d, x.wrapping_add(y));
        }
        0x0C18 | 0x0818 => { // ISCADD
            let mut x = av; let mut y = ib(t, cb);
            if bits(i, 49, 1) == 1 { x = x.wrapping_neg(); }
            if bits(i, 48, 1) == 1 { y = y.wrapping_neg(); }
            t.set(d, (x << bits(i, 39, 5)).wrapping_add(y));
        }
        0x0CC0 | 0x08C0 => { // IADD3
            let (mut x, mut y, mut z) = (av, ib(t, cb), c39);
            if bits(i, 51, 1) == 1 { x = x.wrapping_neg(); }
            if bits(i, 50, 1) == 1 { y = y.wrapping_neg(); }
            if bits(i, 49, 1) == 1 { z = z.wrapping_neg(); }
            t.set(d, x.wrapping_add(y).wrapping_add(z));
        }
        0x0C40 | 0x0840 => { // LOP
            let x = if bits(i, 39, 1) == 1 { !av } else { av };
            let y = { let b = ib(t, cb); if bits(i, 40, 1) == 1 { !b } else { b } };
            t.set(d, match bits(i, 41, 2) { 0 => x & y, 1 => x | y, 2 => x ^ y, _ => y });
        }
        0x0C20 | 0x0820 => { // IMNMX: pred39 ? min : max
            let y = ib(t, cb);
            let lt = if bits(i, 48, 1) == 1 { (av as i32) < (y as i32) } else { av < y };
            let mn = if lt { av } else { y };
            let mx = if lt { y } else { av };
            t.set(d, if p39 { mn } else { mx });
        }
        0x0C60 | 0x0860 => { // FMNMX
            let (x, y) = (f(av), fb(t, cb));
            t.set(d, u(if p39 { x.min(y) } else { x.max(y) }));
        }
        0x0CA0 | 0x08A0 => { // SEL
            let y = ib(t, cb);
            t.set(d, if p39 { av } else { y });
        }
        0x0C98 | 0x0898 => { // MOV (int form; reached only for imm here)
            t.set(d, ib(t, cb));
        }
        0x0C90 | 0x0890 => { // RRO: range reduction, pass-through
            let mut v = fb(t, cb);
            if bits(i, 49, 1) == 1 { v = v.abs(); }
            if bits(i, 45, 1) == 1 { v = -v; }
            t.set(d, u(v));
        }
        0x0CB8 | 0x08B8 => { // I2F
            let y = ib(t, cb);
            let sz = bits(i, 10, 2);
            let signed = bits(i, 13, 1) == 1;
            let sel = bits(i, 41, 2);
            let raw = match sz { 0 => (y >> (sel * 8)) & 0xFF, 1 => (y >> (sel * 16)) & 0xFFFF, _ => y };
            let mut v = if signed {
                match sz { 0 => raw as u8 as i8 as f32, 1 => raw as u16 as i16 as f32, _ => raw as i32 as f32 }
            } else { raw as f32 };
            if bits(i, 49, 1) == 1 { v = v.abs(); }
            if bits(i, 45, 1) == 1 { v = -v; }
            t.set(d, u(v));
        }
        0x0CE0 | 0x08E0 => { // I2I
            let y = ib(t, cb);
            let (ss, ds) = (bits(i, 10, 2), bits(i, 8, 2));
            let sel = bits(i, 41, 2);
            let src_signed = bits(i, 13, 1) == 1;
            let raw = match ss { 0 => (y >> (sel * 8)) & 0xFF, 1 => (y >> (sel * 16)) & 0xFFFF, _ => y };
            let mut v: i64 = if src_signed {
                match ss { 0 => raw as u8 as i8 as i64, 1 => raw as u16 as i16 as i64, _ => raw as i32 as i64 }
            } else { raw as i64 };
            if bits(i, 49, 1) == 1 { v = v.abs(); }
            if bits(i, 45, 1) == 1 { v = -v; }
            if bits(i, 50, 1) == 1 {
                let dst_signed = bits(i, 12, 1) == 1;
                let (lo, hi) = match (ds, dst_signed) { (0, true) => (-128, 127), (0, false) => (0, 255), (1, true) => (-32768, 32767), (1, false) => (0, 65535), (_, true) => (i32::MIN as i64, i32::MAX as i64), _ => (0, u32::MAX as i64) };
                v = v.clamp(lo, hi);
            }
            let r = match ds { 0 => v as u32 & 0xFF, 1 => v as u32 & 0xFFFF, _ => v as u32 };
            t.set(d, r);
        }
        0x0CB0 | 0x08B0 => { // F2I
            let mut v = fb(t, cb);
            if bits(i, 49, 1) == 1 { v = v.abs(); }
            if bits(i, 45, 1) == 1 { v = -v; }
            let v = match bits(i, 39, 2) { 0 => v.round_ties_even(), 1 => v.floor(), 2 => v.ceil(), _ => v.trunc() };
            let r = if bits(i, 12, 1) == 1 { v as i32 as u32 } else { v as u32 };
            t.set(d, r);
        }
        0x0CA8 | 0x08A8 => { // F2F (rounding to integral when bit 42 set)
            let mut v = fb(t, cb);
            if bits(i, 49, 1) == 1 { v = v.abs(); }
            if bits(i, 45, 1) == 1 { v = -v; }
            if bits(i, 42, 1) == 1 {
                v = match bits(i, 39, 2) { 0 => v.round_ties_even(), 1 => v.floor(), 2 => v.ceil(), _ => v.trunc() };
            }
            if bits(i, 50, 1) == 1 { v = v.clamp(0.0, 1.0); }
            t.set(d, u(v));
        }
        0x0C00 | 0x0800 => { // BFE: b = position | length << 8
            let y = ib(t, cb);
            let (pos, len) = (y & 0xFF, (y >> 8) & 0xFF);
            let r = if len == 0 { 0 } else {
                let sh = av.checked_shr(pos).unwrap_or(if bits(i, 48, 1) == 1 && (av as i32) < 0 { u32::MAX } else { 0 });
                let mask = if len >= 32 { u32::MAX } else { (1 << len) - 1 };
                let v = sh & mask;
                if bits(i, 48, 1) == 1 && len < 32 && v >> (len - 1) & 1 == 1 { v | !mask } else { v }
            };
            t.set(d, r);
        }
        0x0BF0 | 0x06F0 => { // BFI: insert a into c at b (position | length << 8)
            let y = ib(t, cb);
            let (pos, len) = (y & 0xFF, (y >> 8) & 0xFF);
            let mask = (if len >= 32 { u32::MAX } else { (1u32 << len) - 1 }).checked_shl(pos).unwrap_or(0);
            t.set(d, (c39 & !mask) | (av.checked_shl(pos).unwrap_or(0) & mask));
        }
        0x0B60 | 0x0660 => { // ISETP
            let r = icmp(bits(i, 49, 3), av, ib(t, cb), bits(i, 48, 1) == 1);
            setp(t, r);
        }
        0x0BB0 | 0x06B0 => { // FSETP
            let mut x = f(av);
            if bits(i, 7, 1) == 1 { x = x.abs(); }
            if bits(i, 43, 1) == 1 { x = -x; }
            let mut y = fb(t, cb);
            if bits(i, 44, 1) == 1 { y = y.abs(); }
            if bits(i, 6, 1) == 1 { y = -y; }
            let r = fcmp(bits(i, 48, 4), x, y);
            setp(t, r);
        }
        0x0B50 | 0x0650 => { // ISET: d = cond ? (bf ? 1.0 : -1) : 0
            let r = icmp(bits(i, 49, 3), av, ib(t, cb), bits(i, 48, 1) == 1);
            let r = match bits(i, 45, 2) { 0 => r && p39, 1 => r || p39, _ => r ^ p39 };
            t.set(d, if r { if bits(i, 44, 1) == 1 { u(1.0) } else { u32::MAX } } else { 0 });
        }
        0x0980 | 0x0180 if form != 0x5 || op16 & 0x0F80 == 0x0980 => return Ok(false),
        _ => {
            // forms that do not follow the reg/cbuf/imm column pattern
            if op16 & 0xFC00 == 0x1C00 { // IADD32I
                let mut x = av;
                if bits(i, 56, 1) == 1 { x = x.wrapping_neg(); }
                t.set(d, x.wrapping_add(bits(i, 20, 32)));
            } else if op16 & 0xFC00 == 0x0400 { // LOP32I
                let x = if bits(i, 55, 1) == 1 { !av } else { av };
                let y = { let b = bits(i, 20, 32); if bits(i, 56, 1) == 1 { !b } else { b } };
                t.set(d, match bits(i, 53, 2) { 0 => x & y, 1 => x | y, 2 => x ^ y, _ => y });
            } else if op16 & 0xFFF8 == 0x5BE0 || op16 & 0xF000 == 0x3000 && op16 & 0xFC00 == 0x3C00 || op16 & 0xFE00 == 0x0200 {
                // LOP3: 3-input LUT
                let (y, lut) = if op16 & 0xFFF8 == 0x5BE0 {
                    (t.get(bits(i, 20, 8)), bits(i, 28, 8))
                } else if op16 & 0xFE00 == 0x0200 {
                    (cb.read(bits(i, 34, 5), bits(i, 20, 14) * 4), bits(i, 48, 8))
                } else {
                    (bits(i, 20, 32), bits(i, 48, 8))
                };
                let mut r = 0u32;
                for k in 0..32 {
                    let idx = ((av >> k) & 1) << 2 | ((y >> k) & 1) << 1 | ((c39 >> k) & 1);
                    r |= ((lut >> idx) & 1) << k;
                }
                t.set(d, r);
            } else if op16 & 0xFFC0 == 0x5B00 || op16 & 0xFE00 == 0x4E00 || op16 & 0xFEC0 == 0x3600 || op16 & 0xFF80 == 0x5100 {
                // XMAD: 16x16 multiply-add
                let (b, c, high_b, mode, psl, merge) = if op16 & 0xFFC0 == 0x5B00 {
                    (t.get(bits(i, 20, 8)), c39, bits(i, 35, 1), bits(i, 50, 3), bits(i, 36, 1), bits(i, 37, 1))
                } else if op16 & 0xFE00 == 0x4E00 {
                    (cb.read(bits(i, 34, 5), bits(i, 20, 14) * 4), c39, bits(i, 52, 1), bits(i, 50, 2), bits(i, 55, 1), bits(i, 56, 1))
                } else if op16 & 0xFF80 == 0x5100 {
                    (c39, cb.read(bits(i, 34, 5), bits(i, 20, 14) * 4), bits(i, 52, 1), bits(i, 50, 2), 0, 0)
                } else {
                    (bits(i, 20, 16), c39, 0, bits(i, 50, 3), bits(i, 36, 1), bits(i, 37, 1))
                };
                let (sa, sb) = (bits(i, 48, 1) == 1, bits(i, 49, 1) == 1);
                let half = |v: u32, hi: bool, s: bool| -> u32 {
                    let h = if hi { v >> 16 } else { v & 0xFFFF };
                    if s { h as u16 as i16 as i32 as u32 } else { h }
                };
                let oa = half(av, bits(i, 53, 1) == 1, sa);
                let obr = if high_b == 1 { b >> 16 } else { b & 0xFFFF };
                let ob = half(b, high_b == 1, sb);
                let mut prod = oa.wrapping_mul(ob);
                if psl == 1 { prod <<= 16; }
                let oc = match mode { 1 => c & 0xFFFF, 2 => c >> 16, 4 => c.wrapping_add(obr << 16), _ => c };
                let mut r = prod.wrapping_add(oc);
                if merge == 1 { r = (r & 0xFFFF) | (obr << 16); }
                t.set(d, r);
            } else if op16 & 0xFF80 == 0x5A00 || op16 & 0xFF80 == 0x4A00 || op16 & 0xFE80 == 0x3400 || op16 & 0xFF80 == 0x5200 {
                // IMAD: d = a*b + c (bit 54: high 32 bits of the product; 48/53: signed a/b)
                let (b, c) = if op16 & 0xFF80 == 0x5200 {
                    (c39, cb.read(bits(i, 34, 5), bits(i, 20, 14) * 4))
                } else if op16 & 0xFE80 == 0x3400 {
                    ((((bits(i, 20, 19) | bits(i, 56, 1) << 19) << 12) as i32 >> 12) as u32, c39)
                } else { (ib(t, cb), c39) };
                let x = if bits(i, 48, 1) == 1 { av as i32 as i64 } else { av as i64 };
                let y = if bits(i, 53, 1) == 1 { b as i32 as i64 } else { b as i64 };
                let p = x.wrapping_mul(y);
                let p = if bits(i, 54, 1) == 1 { (p >> 32) as u32 } else { p as u32 };
                let p = if bits(i, 51, 1) == 1 { p.wrapping_neg() } else { p };
                let c = if bits(i, 52, 1) == 1 { c.wrapping_neg() } else { c };
                t.set(d, p.wrapping_add(c));
            } else if op16 & 0xFFF8 == 0xF0C8 { // S2R
                let v = match bits(i, 20, 8) { 0x20 | 0x21 => 0, _ => 0 };
                t.set(d, v);
            } else if op16 & 0xFFF8 == 0x5090 { // PSETP
                let pa = { let p = t.pred[bits(i, 12, 3) as usize]; if bits(i, 15, 1) == 1 { !p } else { p } };
                let pb = { let p = t.pred[bits(i, 29, 3) as usize]; if bits(i, 32, 1) == 1 { !p } else { p } };
                let r = match bits(i, 24, 2) { 0 => pa && pb, 1 => pa || pb, _ => pa ^ pb };
                setp(t, r);
            } else {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
