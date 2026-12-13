//! Maxwell (SM 5.x) shader interpreter: runs vertex and fragment programs on the CPU.
//! Covers the instructions simple GLSL compiles to (attribute I/O, moves, float ALU, MUFU).

/// One shader invocation's state.
pub struct Thread {
    pub r: [u32; 256],
    pub pred: [bool; 8],
    /// Input attribute space (byte address / 4): position at 0x70, generic i at 0x80 + 16*i.
    pub attr_in: [f32; 0x100],
    pub attr_out: [f32; 0x100],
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

fn f(v: u32) -> f32 { f32::from_bits(v) }
fn u(v: f32) -> u32 { v.to_bits() }
fn bits(i: u64, lo: u32, n: u32) -> u32 { ((i >> lo) & ((1u64 << n) - 1)) as u32 }

impl Thread {
    pub fn new() -> Self {
        Thread { r: [0; 256], pred: [false, false, false, false, false, false, false, true], attr_in: [0.0; 0x100], attr_out: [0.0; 0x100] }
    }
    fn get(&self, n: u32) -> u32 { if n == 255 { 0 } else { self.r[n as usize] } }
    fn set(&mut self, n: u32, v: u32) { if n != 255 { self.r[n as usize] = v; } }
}

/// Runs the program to EXIT. Returns the number of instructions executed, or an error for an
/// unknown instruction (reported once by the caller).
pub fn run(p: &Program, t: &mut Thread, ip: Option<&Interp>, cb: &mut dyn Cbuf) -> Result<u64, String> {
    let mut pc = 0usize;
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
        if t.pred[pg] == pneg { continue; }
        let d = bits(i, 0, 8);
        let a = bits(i, 8, 8);
        let op16 = (i >> 48) as u32;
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
            // NOP, DEPBAR, BAR-ish, SYNC/BRK/SSY/PBK we treat as no-ops for straight-line code
            x if x == 0x50B0 >> 3 || x == 0xF0F0 >> 3 || x == 0xE290 >> 3 || x == 0xE2A0 >> 3 || x == 0xF0F8 >> 3 => {}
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
                    let v = if idx < 0x100 { t.attr_in[idx] } else { 0.0 };
                    t.set(d + k, u(v));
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
            _ => return Err(format!("unknown shader instruction {i:016x} at {}", pc - 1)),
        }
    }
    Ok(n)
}
