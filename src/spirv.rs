//! Maxwell shader -> SPIR-V translator (for the Vulkan renderer).
//!
//! Control flow is lowered to a dispatcher: `loop { switch (pc) { case block: ...; pc = next; } }`.
//! This accepts any branch structure (BRA, SSY/SYNC, PBK/BRK) while staying structured SPIR-V.
//! Semantics mirror `shader.rs` (the CPU interpreter), which is the reference.

use std::collections::{BTreeSet, HashMap};

// ---------------------------------------------------------------- SPIR-V builder

#[derive(Default)]
struct Sections {
    caps: Vec<u32>,
    ext: Vec<u32>,
    entry: Vec<u32>,
    modes: Vec<u32>,
    annot: Vec<u32>,
    globals: Vec<u32>,
    func: Vec<u32>,
}

fn op(dst: &mut Vec<u32>, code: u32, args: &[u32]) {
    dst.push(((args.len() as u32 + 1) << 16) | code);
    dst.extend_from_slice(args);
}

fn string_words(s: &str) -> Vec<u32> {
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    while b.len() % 4 != 0 { b.push(0); }
    b.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
}

struct B {
    s: Sections,
    next: u32,
    types: HashMap<Vec<u32>, u32>,
    consts: HashMap<(u32, u32), u32>,
    glsl: u32,
}

impl B {
    fn new() -> Self {
        let mut b = B { s: Sections::default(), next: 1, types: HashMap::new(), consts: HashMap::new(), glsl: 0 };
        op(&mut b.s.caps, 17, &[1]); // Capability Shader
        b.glsl = b.id();
        let mut a = vec![b.glsl];
        a.extend(string_words("GLSL.std.450"));
        op(&mut b.s.ext, 11, &a);
        b
    }
    fn id(&mut self) -> u32 { let i = self.next; self.next += 1; i }
    fn ty(&mut self, code: u32, args: &[u32]) -> u32 {
        let mut key = vec![code];
        key.extend_from_slice(args);
        if let Some(&t) = self.types.get(&key) { return t; }
        let t = self.id();
        let mut a = vec![t];
        a.extend_from_slice(args);
        op(&mut self.s.globals, code, &a);
        self.types.insert(key, t);
        t
    }
    fn void(&mut self) -> u32 { self.ty(19, &[]) }
    fn bool_t(&mut self) -> u32 { self.ty(20, &[]) }
    fn u32_t(&mut self) -> u32 { self.ty(21, &[32, 0]) }
    fn i32_t(&mut self) -> u32 { self.ty(21, &[32, 1]) }
    fn f32_t(&mut self) -> u32 { self.ty(22, &[32]) }
    fn vec4(&mut self) -> u32 { let f = self.f32_t(); self.ty(23, &[f, 4]) }
    fn ptr(&mut self, class: u32, t: u32) -> u32 { self.ty(32, &[class, t]) }
    fn cu(&mut self, v: u32) -> u32 {
        let t = self.u32_t();
        if let Some(&c) = self.consts.get(&(t, v)) { return c; }
        let c = self.id();
        op(&mut self.s.globals, 43, &[t, c, v]);
        self.consts.insert((t, v), c);
        c
    }
    fn cf(&mut self, v: f32) -> u32 {
        let t = self.f32_t();
        if let Some(&c) = self.consts.get(&(t, v.to_bits())) { return c; }
        let c = self.id();
        op(&mut self.s.globals, 43, &[t, c, v.to_bits()]);
        self.consts.insert((t, v.to_bits()), c);
        c
    }
    fn cbool(&mut self, v: bool) -> u32 {
        let t = self.bool_t();
        let key = (t, v as u32);
        if let Some(&c) = self.consts.get(&key) { return c; }
        let c = self.id();
        op(&mut self.s.globals, if v { 41 } else { 42 }, &[t, c]);
        self.consts.insert(key, c);
        c
    }
    fn var(&mut self, class: u32, t: u32) -> u32 {
        let p = self.ptr(class, t);
        let v = self.id();
        if class == 6 {
            let null = self.null(t);
            op(&mut self.s.globals, 59, &[p, v, class, null]);
        } else {
            op(&mut self.s.globals, 59, &[p, v, class]);
        }
        v
    }
    fn null(&mut self, t: u32) -> u32 {
        let key = (t, 0xDEAD_0000);
        if let Some(&c) = self.consts.get(&key) { return c; }
        let c = self.id();
        op(&mut self.s.globals, 46, &[t, c]);
        self.consts.insert(key, c);
        c
    }
    fn decorate(&mut self, target: u32, args: &[u32]) {
        let mut a = vec![target];
        a.extend_from_slice(args);
        op(&mut self.s.annot, 71, &a);
    }
    // function-body helpers
    fn f(&mut self, code: u32, ty: u32, args: &[u32]) -> u32 {
        let r = self.id();
        let mut a = vec![ty, r];
        a.extend_from_slice(args);
        op(&mut self.s.func, code, &a);
        r
    }
    fn fv(&mut self, code: u32, args: &[u32]) { op(&mut self.s.func, code, args); }
    fn ext(&mut self, ty: u32, inst: u32, args: &[u32]) -> u32 {
        let r = self.id();
        let mut a = vec![ty, r, self.glsl, inst];
        a.extend_from_slice(args);
        op(&mut self.s.func, 12, &a);
        r
    }
    fn label(&mut self, l: u32) { self.fv(248, &[l]); }
    fn branch(&mut self, l: u32) { self.fv(249, &[l]); }
    fn load(&mut self, ty: u32, p: u32) -> u32 { self.f(61, ty, &[p]) }
    fn store(&mut self, p: u32, v: u32) { self.fv(62, &[p, v]); }

    fn finish(self) -> Vec<u32> {
        let mut w = vec![0x0723_0203, 0x0001_0300, 0, self.next, 0];
        w.extend(self.s.caps);
        w.extend(self.s.ext);
        let mut mm = Vec::new();
        op(&mut mm, 14, &[0, 1]); // Logical, GLSL450
        w.extend(mm);
        w.extend(self.s.entry);
        w.extend(self.s.modes);
        w.extend(self.s.annot);
        w.extend(self.s.globals);
        w.extend(self.s.func);
        w
    }
}

// ---------------------------------------------------------------- translator

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage { Vertex, Fragment }

/// Resources a translated shader expects (the renderer binds them by these numbers).
#[derive(Default, Debug, Clone)]
pub struct Iface {
    /// Constant buffer indices read (bound as storage buffers at binding `cbuf_binding(stage, idx)`).
    pub cbufs: BTreeSet<u32>,
    /// Texture handle byte offsets (in the texture constant buffer), in binding order.
    pub textures: Vec<u32>,
    /// Vertex: generic attributes read (location = index); Fragment: varyings read.
    pub inputs: BTreeSet<u32>,
    /// Vertex: generic varyings written.
    pub outputs: BTreeSet<u32>,
}

pub fn cbuf_binding(stage: Stage, idx: u32) -> u32 { (if stage == Stage::Vertex { 0 } else { 18 }) + idx }
pub fn tex_binding(stage: Stage, k: usize) -> u32 { (if stage == Stage::Vertex { 40 } else { 56 }) + k as u32 }
/// Vertex input location carrying the original vertex id (bitcast in .x).
pub const VERTEX_ID_LOCATION: u32 = 31;

fn bits(i: u64, lo: u32, n: u32) -> u32 { ((i >> lo) & ((1u64 << n) - 1)) as u32 }

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Plain,
    Bra(usize),
    Push(u8, usize), // 0 ssy, 1 pbk, 2 pcnt
    Sync,
    Brk,
    Cont,
    Exit,
    Kil,
}

fn classify(i: u64, pc: usize) -> Kind {
    let op16 = (i >> 48) as u32;
    let target = || {
        let off = ((bits(i, 20, 24) as i32) << 8) >> 8;
        (pc as i64 + 1 + (off / 8) as i64) as usize
    };
    match op16 >> 3 {
        x if x == 0xE300 >> 3 => Kind::Exit,
        x if x == 0xE240 >> 3 => Kind::Bra(target()),
        x if x == 0xE290 >> 3 => Kind::Push(0, target()),
        x if x == 0xE2A0 >> 3 => Kind::Push(1, target()),
        x if x == 0xE2B0 >> 3 => Kind::Push(2, target()),
        x if x == 0xF0F8 >> 3 => Kind::Sync,
        x if x == 0xE340 >> 3 => Kind::Brk,
        x if x == 0xE350 >> 3 => Kind::Cont,
        x if x == 0xE330 >> 3 => Kind::Kil,
        _ => Kind::Plain,
    }
}

struct T {
    b: B,
    stage: Stage,
    iface: Iface,
    regs: HashMap<u32, u32>,  // register -> Private uint variable
    preds: HashMap<u32, u32>, // predicate -> Private bool variable
    pc_var: u32,
    stacks: [(u32, u32); 3], // (array var, sp var)
    in_vars: HashMap<u32, u32>,
    out_vars: HashMap<u32, u32>,
    position: u32,
    frag_coord: u32,
    frag_out: u32,
    cbuf_vars: HashMap<u32, u32>,
    tex_vars: Vec<u32>,
    interface: Vec<u32>,
    merge_label: u32,
    sw_merge: u32,
}

const PRIVATE: u32 = 6;

impl T {
    fn uty(&mut self) -> u32 { self.b.u32_t() }
    fn fty(&mut self) -> u32 { self.b.f32_t() }
    fn bty(&mut self) -> u32 { self.b.bool_t() }

    fn reg_var(&mut self, r: u32) -> u32 {
        if let Some(&v) = self.regs.get(&r) { return v; }
        let u = self.uty();
        let v = self.b.var(PRIVATE, u);
        self.regs.insert(r, v);
        v
    }
    fn get(&mut self, r: u32) -> u32 {
        if r == 255 { return self.b.cu(0); }
        let v = self.reg_var(r);
        let u = self.uty();
        self.b.load(u, v)
    }
    fn set(&mut self, r: u32, val: u32) {
        if r == 255 { return; }
        let v = self.reg_var(r);
        self.b.store(v, val);
    }
    fn getf(&mut self, r: u32) -> u32 { let x = self.get(r); self.bc_f(x) }
    fn setf(&mut self, r: u32, val: u32) { let u = self.uty(); let x = self.b.f(124, u, &[val]); self.set(r, x); }
    fn bc_f(&mut self, x: u32) -> u32 { let f = self.fty(); self.b.f(124, f, &[x]) }
    fn bc_u(&mut self, x: u32) -> u32 { let u = self.uty(); self.b.f(124, u, &[x]) }
    fn pred_var(&mut self, p: u32) -> u32 {
        if let Some(&v) = self.preds.get(&p) { return v; }
        let bt = self.bty();
        let v = self.b.var(PRIVATE, bt);
        self.preds.insert(p, v);
        v
    }
    fn pred(&mut self, p: u32) -> u32 {
        if p == 7 { return self.b.cbool(true); }
        let v = self.pred_var(p);
        let bt = self.bty();
        self.b.load(bt, v)
    }
    fn set_pred(&mut self, p: u32, val: u32) {
        if p == 7 { return; }
        let v = self.pred_var(p);
        self.b.store(v, val);
    }
    fn not(&mut self, x: u32) -> u32 { let bt = self.bty(); self.b.f(168, bt, &[x]) }

    fn cbuf_var(&mut self, idx: u32) -> u32 {
        if let Some(&v) = self.cbuf_vars.get(&idx) { return v; }
        // struct { uint data[]; } StorageBuffer
        let u = self.uty();
        let arr = self.b.ty(29, &[u]);
        let st = self.b.id();
        op(&mut self.b.s.globals, 30, &[st, arr]);
        self.b.decorate(arr, &[6, 4]); // ArrayStride 4
        self.b.decorate(st, &[2]); // Block
        op(&mut self.b.s.annot, 72, &[st, 0, 35, 0]); // member Offset 0
        op(&mut self.b.s.annot, 72, &[st, 0, 24]); // member NonWritable
        let v = self.b.var(12, st);
        self.b.decorate(v, &[34, 0]);
        self.b.decorate(v, &[33, cbuf_binding(self.stage, idx)]);
        self.cbuf_vars.insert(idx, v);
        self.iface.cbufs.insert(idx);
        v
    }
    /// Reads c[idx][byte_off] where byte_off is an SSA uint.
    fn cbuf_read(&mut self, idx: u32, byte_off: u32) -> u32 {
        let v = self.cbuf_var(idx);
        let u = self.uty();
        let two = self.b.cu(2);
        let word = self.b.f(194, u, &[byte_off, two]);
        let zero = self.b.cu(0);
        let p = self.b.ptr(12, u);
        let ptr = self.b.f(65, p, &[v, zero, word]);
        self.b.load(u, ptr)
    }

    fn input(&mut self, loc: u32) -> u32 {
        if let Some(&v) = self.in_vars.get(&loc) { return v; }
        let v4 = self.b.vec4();
        let v = self.b.var(1, v4);
        self.b.decorate(v, &[30, loc]);
        self.interface.push(v);
        self.in_vars.insert(loc, v);
        self.iface.inputs.insert(loc);
        v
    }
    fn output(&mut self, loc: u32) -> u32 {
        if let Some(&v) = self.out_vars.get(&loc) { return v; }
        let v4 = self.b.vec4();
        let v = self.b.var(3, v4);
        self.b.decorate(v, &[30, loc]);
        self.interface.push(v);
        self.out_vars.insert(loc, v);
        self.iface.outputs.insert(loc);
        v
    }
    fn vec_comp_ptr(&mut self, class: u32, var: u32, comp: u32) -> u32 {
        let f = self.fty();
        let p = self.b.ptr(class, f);
        let c = self.b.cu(comp);
        self.b.f(65, p, &[var, c])
    }

    /// Vertex attribute load (byte address `addr`, constant).
    fn attr_load(&mut self, addr: u32) -> u32 {
        let w = addr / 4;
        match w {
            0xBF => {
                // vertex id, supplied by the renderer in location 31 .x
                let v = self.input(VERTEX_ID_LOCATION);
                let p = self.vec_comp_ptr(1, v, 0);
                let f = self.fty();
                let x = self.b.load(f, p);
                self.bc_u(x)
            }
            0x20..=0x9F => {
                let (loc, comp) = ((w - 0x20) / 4, (w - 0x20) % 4);
                let v = self.input(loc);
                let p = self.vec_comp_ptr(1, v, comp);
                let f = self.fty();
                let x = self.b.load(f, p);
                self.bc_u(x)
            }
            _ => self.b.cu(0),
        }
    }
    fn attr_store(&mut self, addr: u32, val: u32) {
        let w = addr / 4;
        let fv = self.bc_f(val);
        match w {
            0x1C..=0x1F => {
                let p = self.vec_comp_ptr(3, self.position, w - 0x1C);
                self.b.store(p, fv);
            }
            0x20..=0x9F => {
                let (loc, comp) = ((w - 0x20) / 4, (w - 0x20) % 4);
                let v = self.output(loc);
                let p = self.vec_comp_ptr(3, v, comp);
                self.b.store(p, fv);
            }
            _ => {}
        }
    }

    fn tex_var(&mut self, handle_off: u32) -> u32 {
        if let Some(k) = self.iface.textures.iter().position(|&h| h == handle_off) { return self.tex_vars[k]; }
        let f = self.fty();
        let img = self.b.ty(25, &[f, 1, 0, 0, 0, 1, 0]);
        let si = self.b.ty(27, &[img]);
        let v = self.b.var(0, si);
        let k = self.iface.textures.len();
        self.b.decorate(v, &[34, 0]);
        self.b.decorate(v, &[33, tex_binding(self.stage, k)]);
        self.iface.textures.push(handle_off);
        self.tex_vars.push(v);
        v
    }

    // ---- operand helpers (mirror shader.rs)
    fn form(i: u64) -> u32 { ((i >> 48) as u32) >> 12 }
    fn imm_f(i: u64) -> f32 { f32::from_bits((bits(i, 20, 19) << 12) | (bits(i, 56, 1) << 31)) }
    fn imm_i(i: u64) -> u32 { (((bits(i, 20, 19) | bits(i, 56, 1) << 19) << 12) as i32 >> 12) as u32 }
    /// Float operand B (register / cbuf / float immediate).
    fn fb(&mut self, i: u64) -> u32 {
        match Self::form(i) {
            0x5 => { let r = bits(i, 20, 8); self.getf(r) }
            0x4 => { let off = self.b.cu(bits(i, 20, 14) * 4); let x = self.cbuf_read(bits(i, 34, 5), off); self.bc_f(x) }
            _ => self.b.cf(Self::imm_f(i)),
        }
    }
    /// Integer operand B.
    fn ib(&mut self, i: u64) -> u32 {
        match Self::form(i) {
            0x5 => self.get(bits(i, 20, 8)),
            0x4 => { let off = self.b.cu(bits(i, 20, 14) * 4); self.cbuf_read(bits(i, 34, 5), off) }
            _ => self.b.cu(Self::imm_i(i)),
        }
    }
    fn fneg_if(&mut self, x: u32, c: bool) -> u32 { if c { let f = self.fty(); self.b.f(127, f, &[x]) } else { x } }
    fn fabs_if(&mut self, x: u32, c: bool) -> u32 { if c { let f = self.fty(); self.b.ext(f, 4, &[x]) } else { x } }
    fn sat_if(&mut self, x: u32, c: bool) -> u32 {
        if c { let f = self.fty(); let (z, o) = (self.b.cf(0.0), self.b.cf(1.0)); self.b.ext(f, 43, &[x, z, o]) } else { x }
    }
    fn ineg_if(&mut self, x: u32, c: bool) -> u32 { if c { let u = self.uty(); self.b.f(126, u, &[x]) } else { x } }
    fn p39(&mut self, i: u64) -> u32 {
        let p = self.pred(bits(i, 39, 3));
        if bits(i, 42, 1) == 1 { self.not(p) } else { p }
    }
    fn setp(&mut self, i: u64, r: u32) {
        let p39 = self.p39(i);
        let bt = self.bty();
        let comb = |t: &mut T, x: u32| -> u32 {
            match bits(i, 45, 2) { 0 => t.b.f(167, bt, &[x, p39]), 1 => t.b.f(166, bt, &[x, p39]), _ => t.b.f(165, bt, &[x, p39]) }
        };
        let v3 = comb(self, r);
        let nr = self.not(r);
        let v0 = comb(self, nr);
        self.set_pred(bits(i, 3, 3), v3);
        self.set_pred(bits(i, 0, 3), v0);
    }
    fn icmp(&mut self, cond: u32, x: u32, y: u32, signed: bool) -> u32 {
        let bt = self.bty();
        let code = match (cond, signed) {
            (0, _) => return self.b.cbool(false),
            (1, true) => 177, (1, false) => 176,
            (2, _) => 170,
            (3, true) => 179, (3, false) => 178,
            (4, true) => 173, (4, false) => 172,
            (5, _) => 171,
            (6, true) => 175, (6, false) => 174,
            _ => return self.b.cbool(true),
        };
        self.b.f(code, bt, &[x, y])
    }
    fn fcmp(&mut self, cond: u32, x: u32, y: u32) -> u32 {
        let bt = self.bty();
        let code = match cond {
            0 => return self.b.cbool(false),
            1 => 184, 2 => 180, 3 => 188, 4 => 186, 5 => 182, 6 => 190,
            7 => { return self.b.f(162, bt, &[x, y]); } // OpOrdered
            8 => { return self.b.f(163, bt, &[x, y]); } // OpUnordered
            9 => 185, 10 => 181, 11 => 189, 12 => 187, 13 => 183, 14 => 191,
            _ => return self.b.cbool(true),
        };
        self.b.f(code, bt, &[x, y])
    }

    /// Emits one non-control-flow instruction. Mirrors shader::run / shader::int_op.
    fn instr(&mut self, i: u64) -> Result<(), String> {
        let op16 = (i >> 48) as u32;
        let d = bits(i, 0, 8);
        let a = bits(i, 8, 8);
        let (u, f) = (self.uty(), self.fty());
        let form = op16 >> 12;
        let x = op16 >> 3;
        // ---- float / attribute group
        if x == 0x50B0 >> 3 || x == 0xF0F0 >> 3 || x == 0xEF98 >> 3 || x == 0xF0A8 >> 3 { return Ok(()); }
        if x == 0xEFD8 >> 3 || x == 0xEFF0 >> 3 {
            if a != 255 { return Err("indexed attribute access".into()); }
            let base = bits(i, 20, 10);
            for k in 0..bits(i, 47, 2) + 1 {
                if x == 0xEFD8 >> 3 { let v = self.attr_load(base + 4 * k); self.set(d + k, v); }
                else { let v = self.get(d + k); self.attr_store(base + 4 * k, v); }
            }
            return Ok(());
        }
        if x >> 5 == 0xE000 >> 8 {
            // IPA
            if self.stage != Stage::Fragment { return Err("IPA outside fragment".into()); }
            let addr = bits(i, 28, 10) / 4;
            let fw = { let p = self.vec_comp_ptr(1, self.frag_coord, 3); self.b.load(f, p) };
            let v = match addr {
                0x1C | 0x1D | 0x1E => { let p = self.vec_comp_ptr(1, self.frag_coord, addr - 0x1C); self.b.load(f, p) }
                0x1F => fw,
                0x20..=0x9F => {
                    let (loc, comp) = ((addr - 0x20) / 4, (addr - 0x20) % 4);
                    let var = self.input(loc);
                    let p = self.vec_comp_ptr(1, var, comp);
                    let val = self.b.load(f, p);
                    self.b.f(133, f, &[val, fw]) // attribute / w, as the hardware interpolates
                }
                _ => self.b.cf(0.0),
            };
            let mode = bits(i, 54, 2);
            let v = if mode == 1 || mode == 3 { let m = self.getf(bits(i, 20, 8)); self.b.f(133, f, &[v, m]) } else { v };
            let v = self.sat_if(v, bits(i, 51, 1) == 1);
            self.setf(d, v);
            return Ok(());
        }
        if x == 0x5080 >> 3 {
            let s = self.getf(a);
            let s = self.fabs_if(s, bits(i, 46, 1) == 1);
            let s = self.fneg_if(s, bits(i, 48, 1) == 1);
            let r = match bits(i, 20, 4) {
                0 => self.b.ext(f, 14, &[s]),
                1 => self.b.ext(f, 13, &[s]),
                2 => self.b.ext(f, 29, &[s]),
                3 => self.b.ext(f, 30, &[s]),
                4 => { let one = self.b.cf(1.0); self.b.f(136, f, &[one, s]) }
                5 => self.b.ext(f, 32, &[s]),
                8 => self.b.ext(f, 31, &[s]),
                _ => s,
            };
            let r = self.sat_if(r, bits(i, 50, 1) == 1);
            self.setf(d, r);
            return Ok(());
        }
        if x >> 1 == 0x0100 >> 4 { let c = self.b.cu(bits(i, 20, 32)); self.set(d, c); return Ok(()); }
        if x == 0x5C98 >> 3 || x == 0x4C98 >> 3 || x == 0x3898 >> 3 {
            let v = if form == 0x3 { self.b.cu(bits(i, 20, 19) | (bits(i, 56, 1) << 19)) } else { self.ib(i) };
            self.set(d, v);
            return Ok(());
        }
        if x == 0x5C68 >> 3 || x == 0x4C68 >> 3 || x == 0x3868 >> 3 {
            let bv = self.fb(i);
            let bv = self.fneg_if(bv, bits(i, 48, 1) == 1);
            let av = self.getf(a);
            let r = self.b.f(133, f, &[av, bv]);
            let r = self.sat_if(r, bits(i, 50, 1) == 1);
            self.setf(d, r);
            return Ok(());
        }
        if x == 0x5C58 >> 3 || x == 0x4C58 >> 3 || x == 0x3858 >> 3 {
            let av = self.getf(a);
            let av = self.fabs_if(av, bits(i, 46, 1) == 1);
            let av = self.fneg_if(av, bits(i, 48, 1) == 1);
            let bv = self.fb(i);
            let bv = self.fabs_if(bv, bits(i, 49, 1) == 1);
            let bv = self.fneg_if(bv, bits(i, 45, 1) == 1);
            let r = self.b.f(129, f, &[av, bv]);
            let r = self.sat_if(r, bits(i, 50, 1) == 1);
            self.setf(d, r);
            return Ok(());
        }
        if x >> 4 == 0x5980 >> 7 || x >> 4 == 0x4980 >> 7 || x >> 4 == 0x3280 >> 7 {
            let bv = self.fb(i);
            let bv = self.fneg_if(bv, bits(i, 48, 1) == 1);
            let cv = self.getf(bits(i, 39, 8));
            let cv = self.fneg_if(cv, bits(i, 49, 1) == 1);
            let av = self.getf(a);
            let r = self.b.ext(f, 50, &[av, bv, cv]);
            let r = self.sat_if(r, bits(i, 50, 1) == 1);
            self.setf(d, r);
            return Ok(());
        }
        if x >> 5 == 0x1E00 >> 8 {
            let av = self.getf(a); let c = self.b.cf(f32::from_bits(bits(i, 20, 32)));
            let r = self.b.f(133, f, &[av, c]); self.setf(d, r); return Ok(());
        }
        if x >> 7 == 0x0800 >> 10 {
            let av = self.getf(a); let c = self.b.cf(f32::from_bits(bits(i, 20, 32)));
            let r = self.b.f(129, f, &[av, c]); self.setf(d, r); return Ok(());
        }
        if x >> 7 == 0x0C00 >> 10 {
            let av = self.getf(a); let c = self.b.cf(f32::from_bits(bits(i, 20, 32))); let dv = self.getf(d);
            let r = self.b.ext(f, 50, &[av, c, dv]); self.setf(d, r); return Ok(());
        }
        if x == 0xEF90 >> 3 {
            let av = self.get(a);
            let imm = self.b.cu(((bits(i, 20, 16) as i16) as i32) as u32);
            let off = self.b.f(128, u, &[av, imm]);
            let v = self.cbuf_read(bits(i, 36, 5), off);
            self.set(d, v);
            return Ok(());
        }
        if op16 & 0xF600 == 0xD000 {
            // TEXS (2D)
            let dst1 = bits(i, 28, 8);
            let var = self.tex_var(bits(i, 36, 13) * 4);
            let uu = self.getf(a);
            let vv = self.getf(bits(i, 20, 8));
            let v2 = self.b.ty(23, &[f, 2]);
            let coord = self.b.f(80, v2, &[uu, vv]);
            let img = self.b.ty(25, &[f, 1, 0, 0, 0, 1, 0]);
            let si = self.b.ty(27, &[img]);
            let s = self.b.load(si, var);
            let v4 = self.b.vec4();
            let lod = self.b.cf(0.0);
            let texel = self.b.f(88, v4, &[s, coord, 2, lod]); // ExplicitLod
            let sel = bits(i, 50, 3) as usize;
            let lut: [u32; 8] = if d != 255 && dst1 != 255 { [0x7, 0xb, 0xd, 0xe, 0xf, 0, 0, 0] } else { [0x1, 0x2, 0x4, 0x8, 0x3, 0x9, 0xa, 0xc] };
            let comps: Vec<u32> = (0..4).filter(|c| lut[sel] >> c & 1 == 1).collect();
            for (k, &c) in comps.iter().enumerate() {
                let e = self.b.f(81, f, &[texel, c]);
                if k < 2 { if d != 255 { self.setf(d + k as u32, e); } }
                else if dst1 != 255 { self.setf(dst1 + (k - 2) as u32, e); }
                else if d != 255 { self.setf(d + k as u32, e); }
            }
            return Ok(());
        }
        self.int_instr(i, op16, d, a)
    }

    fn int_instr(&mut self, i: u64, op16: u32, d: u32, a: u32) -> Result<(), String> {
        let (u, f, bt) = (self.uty(), self.fty(), self.bty());
        let form = op16 >> 12;
        let base = match form { 0x5 | 0x4 => op16 & 0x0FF8, 0x3 => op16 & 0x0EF8, _ => 0xFFFF };
        let base = match base & 0x0FF0 { 0x0B60 | 0x0660 | 0x0BB0 | 0x06B0 | 0x0B50 | 0x0650 => base & 0x0FF0, _ => base };
        let unknown = || Err(format!("unsupported shader instruction {i:016x}"));
        let c32 = |t: &mut T, v: u32| t.b.cu(v);
        match base {
            0x0C48 | 0x0848 => { // SHL (shift >= 32 -> 0)
                let av = self.get(a); let y = self.ib(i); let m = c32(self, 0xFF); let sh = self.b.f(199, u, &[y, m]);
                let lim = c32(self, 32); let big = self.b.f(174, bt, &[sh, lim]);
                let r = self.b.f(196, u, &[av, sh]); let z = c32(self, 0); let r = self.b.f(169, u, &[big, z, r]);
                self.set(d, r);
            }
            0x0C28 | 0x0828 => { // SHR
                let av = self.get(a); let y = self.ib(i); let m = c32(self, 0xFF); let sh = self.b.f(199, u, &[y, m]);
                let r = if bits(i, 48, 1) == 1 {
                    let c31 = c32(self, 31); let sh = self.b.ext(u, 38, &[sh, c31]); self.b.f(195, u, &[av, sh])
                } else {
                    let lim = c32(self, 32); let big = self.b.f(174, bt, &[sh, lim]);
                    let r = self.b.f(194, u, &[av, sh]); let z = c32(self, 0); self.b.f(169, u, &[big, z, r])
                };
                self.set(d, r);
            }
            0x0C10 | 0x0810 | 0x0C18 | 0x0818 => { // IADD / ISCADD
                let av = self.get(a); let av = self.ineg_if(av, bits(i, 49, 1) == 1);
                let y = self.ib(i); let y = self.ineg_if(y, bits(i, 48, 1) == 1);
                let av = if base & 0xFF == 0x18 { let s = c32(self, bits(i, 39, 5)); self.b.f(196, u, &[av, s]) } else { av };
                let r = self.b.f(128, u, &[av, y]); self.set(d, r);
            }
            0x0CC0 | 0x08C0 => { // IADD3
                let av = self.get(a); let av = self.ineg_if(av, bits(i, 51, 1) == 1);
                let y = self.ib(i); let y = self.ineg_if(y, bits(i, 50, 1) == 1);
                let c = self.get(bits(i, 39, 8)); let c = self.ineg_if(c, bits(i, 49, 1) == 1);
                let r = self.b.f(128, u, &[av, y]); let r = self.b.f(128, u, &[r, c]); self.set(d, r);
            }
            0x0C40 | 0x0840 => { // LOP
                let av = self.get(a); let av = if bits(i, 39, 1) == 1 { self.b.f(200, u, &[av]) } else { av };
                let y = self.ib(i); let y = if bits(i, 40, 1) == 1 { self.b.f(200, u, &[y]) } else { y };
                let r = match bits(i, 41, 2) { 0 => self.b.f(199, u, &[av, y]), 1 => self.b.f(197, u, &[av, y]), 2 => self.b.f(198, u, &[av, y]), _ => y };
                self.set(d, r);
            }
            0x0C20 | 0x0820 => { // IMNMX
                let av = self.get(a); let y = self.ib(i); let p = self.p39(i);
                let (mn, mx) = if bits(i, 48, 1) == 1 { (39, 42) } else { (38, 41) };
                let lo = self.b.ext(u, mn, &[av, y]); let hi = self.b.ext(u, mx, &[av, y]);
                let r = self.b.f(169, u, &[p, lo, hi]); self.set(d, r);
            }
            0x0C60 | 0x0860 => { // FMNMX
                let av = self.getf(a); let y = self.fb(i); let p = self.p39(i);
                let lo = self.b.ext(f, 37, &[av, y]); let hi = self.b.ext(f, 40, &[av, y]);
                let r = self.b.f(169, f, &[p, lo, hi]); self.setf(d, r);
            }
            0x0CA0 | 0x08A0 => { let av = self.get(a); let y = self.ib(i); let p = self.p39(i); let r = self.b.f(169, u, &[p, av, y]); self.set(d, r); }
            0x0C98 | 0x0898 => { let y = self.ib(i); self.set(d, y); }
            0x0C90 | 0x0890 => { // RRO
                let v = self.fb(i); let v = self.fabs_if(v, bits(i, 49, 1) == 1); let v = self.fneg_if(v, bits(i, 45, 1) == 1); self.setf(d, v);
            }
            0x0CB8 | 0x08B8 => { // I2F
                let y = self.ib(i);
                let sz = bits(i, 10, 2); let signed = bits(i, 13, 1) == 1; let sel = bits(i, 41, 2);
                let v = match sz {
                    0 | 1 => {
                        let w = if sz == 0 { 8 } else { 16 };
                        let (o, c) = (c32(self, sel * w), c32(self, w));
                        if signed { let it = self.b.i32_t(); let e = self.b.f(202, it, &[y, o, c]); self.b.f(111, f, &[e]) }
                        else { let e = self.b.f(203, u, &[y, o, c]); self.b.f(112, f, &[e]) }
                    }
                    _ => if signed { self.b.f(111, f, &[y]) } else { self.b.f(112, f, &[y]) },
                };
                let v = self.fabs_if(v, bits(i, 49, 1) == 1); let v = self.fneg_if(v, bits(i, 45, 1) == 1);
                self.setf(d, v);
            }
            0x0CB0 | 0x08B0 => { // F2I
                let v = self.fb(i); let v = self.fabs_if(v, bits(i, 49, 1) == 1); let v = self.fneg_if(v, bits(i, 45, 1) == 1);
                let v = match bits(i, 39, 2) { 0 => self.b.ext(f, 2, &[v]), 1 => self.b.ext(f, 8, &[v]), 2 => self.b.ext(f, 9, &[v]), _ => self.b.ext(f, 3, &[v]) };
                let r = if bits(i, 12, 1) == 1 { let it = self.b.i32_t(); let s = self.b.f(110, it, &[v]); self.b.f(124, u, &[s]) } else {
                    let z = self.b.cf(0.0); let v = self.b.ext(f, 40, &[v, z]); self.b.f(109, u, &[v]) };
                self.set(d, r);
            }
            0x0CE0 | 0x08E0 => { // I2I (sign/zero extension of sub-words, no saturation)
                let y = self.ib(i);
                let (ss, sel) = (bits(i, 10, 2), bits(i, 41, 2));
                let v = if ss < 2 {
                    let w = if ss == 0 { 8 } else { 16 };
                    let (o, c) = (c32(self, sel * w), c32(self, w));
                    if bits(i, 13, 1) == 1 { let it = self.b.i32_t(); let e = self.b.f(202, it, &[y, o, c]); self.b.f(124, u, &[e]) }
                    else { self.b.f(203, u, &[y, o, c]) }
                } else { y };
                let v = if bits(i, 49, 1) == 1 { let it = self.b.i32_t(); let s = self.b.f(124, it, &[v]); let ab = self.b.ext(it, 5, &[s]); self.b.f(124, u, &[ab]) } else { v };
                let v = self.ineg_if(v, bits(i, 45, 1) == 1);
                let v = match bits(i, 8, 2) { 0 => { let m = c32(self, 0xFF); self.b.f(199, u, &[v, m]) } 1 => { let m = c32(self, 0xFFFF); self.b.f(199, u, &[v, m]) } _ => v };
                self.set(d, v);
            }
            0x0CA8 | 0x08A8 => { // F2F
                let v = self.fb(i); let v = self.fabs_if(v, bits(i, 49, 1) == 1); let v = self.fneg_if(v, bits(i, 45, 1) == 1);
                let v = if bits(i, 42, 1) == 1 { match bits(i, 39, 2) { 0 => self.b.ext(f, 2, &[v]), 1 => self.b.ext(f, 8, &[v]), 2 => self.b.ext(f, 9, &[v]), _ => self.b.ext(f, 3, &[v]) } } else { v };
                let v = self.sat_if(v, bits(i, 50, 1) == 1);
                self.setf(d, v);
            }
            0x0C00 | 0x0800 => { // BFE
                let av = self.get(a); let y = self.ib(i);
                let m = c32(self, 0xFF); let pos = self.b.f(199, u, &[y, m]);
                let e8 = c32(self, 8); let len = self.b.f(194, u, &[y, e8]); let len = self.b.f(199, u, &[len, m]);
                let r = if bits(i, 48, 1) == 1 { let it = self.b.i32_t(); let e = self.b.f(202, it, &[av, pos, len]); self.b.f(124, u, &[e]) } else { self.b.f(203, u, &[av, pos, len]) };
                self.set(d, r);
            }
            0x0BF0 | 0x06F0 => { // BFI
                let av = self.get(a); let y = self.ib(i); let c = self.get(bits(i, 39, 8));
                let m = c32(self, 0xFF); let pos = self.b.f(199, u, &[y, m]);
                let e8 = c32(self, 8); let len = self.b.f(194, u, &[y, e8]); let len = self.b.f(199, u, &[len, m]);
                let r = self.b.f(201, u, &[c, av, pos, len]); self.set(d, r);
            }
            0x0B60 | 0x0660 => { let av = self.get(a); let y = self.ib(i); let r = self.icmp(bits(i, 49, 3), av, y, bits(i, 48, 1) == 1); self.setp(i, r); }
            0x0BB0 | 0x06B0 => {
                let av = self.getf(a); let av = self.fabs_if(av, bits(i, 7, 1) == 1); let av = self.fneg_if(av, bits(i, 43, 1) == 1);
                let y = self.fb(i); let y = self.fabs_if(y, bits(i, 44, 1) == 1); let y = self.fneg_if(y, bits(i, 6, 1) == 1);
                let r = self.fcmp(bits(i, 48, 4), av, y); self.setp(i, r);
            }
            0x0B50 | 0x0650 => { // ISET
                let av = self.get(a); let y = self.ib(i);
                let r = self.icmp(bits(i, 49, 3), av, y, bits(i, 48, 1) == 1);
                let p = self.p39(i);
                let r = match bits(i, 45, 2) { 0 => self.b.f(167, bt, &[r, p]), 1 => self.b.f(166, bt, &[r, p]), _ => self.b.f(165, bt, &[r, p]) };
                let t = if bits(i, 44, 1) == 1 { c32(self, 1.0f32.to_bits()) } else { c32(self, u32::MAX) };
                let z = c32(self, 0);
                let v = self.b.f(169, u, &[r, t, z]); self.set(d, v);
            }
            _ => {
                if op16 & 0xFC00 == 0x1C00 {
                    let av = self.get(a); let av = self.ineg_if(av, bits(i, 56, 1) == 1);
                    let c = c32(self, bits(i, 20, 32)); let r = self.b.f(128, u, &[av, c]); self.set(d, r);
                } else if op16 & 0xFC00 == 0x0400 {
                    let av = self.get(a); let av = if bits(i, 55, 1) == 1 { self.b.f(200, u, &[av]) } else { av };
                    let y = bits(i, 20, 32); let y = c32(self, if bits(i, 56, 1) == 1 { !y } else { y });
                    let r = match bits(i, 53, 2) { 0 => self.b.f(199, u, &[av, y]), 1 => self.b.f(197, u, &[av, y]), 2 => self.b.f(198, u, &[av, y]), _ => y };
                    self.set(d, r);
                } else if op16 & 0xFFF8 == 0x5BE0 || op16 & 0xFC00 == 0x3C00 || op16 & 0xFE00 == 0x0200 {
                    let (y, lut) = if op16 & 0xFFF8 == 0x5BE0 { (self.get(bits(i, 20, 8)), bits(i, 28, 8)) }
                        else if op16 & 0xFE00 == 0x0200 { let o = c32(self, bits(i, 20, 14) * 4); (self.cbuf_read(bits(i, 34, 5), o), bits(i, 48, 8)) }
                        else { (c32(self, bits(i, 20, 32)), bits(i, 48, 8)) };
                    let av = self.get(a); let c = self.get(bits(i, 39, 8));
                    // sum of minterms
                    let mut acc = c32(self, 0);
                    for idx in 0..8u32 {
                        if lut >> idx & 1 == 0 { continue; }
                        let ta = if idx & 4 != 0 { av } else { self.b.f(200, u, &[av]) };
                        let tb = if idx & 2 != 0 { y } else { self.b.f(200, u, &[y]) };
                        let tc = if idx & 1 != 0 { c } else { self.b.f(200, u, &[c]) };
                        let m = self.b.f(199, u, &[ta, tb]); let m = self.b.f(199, u, &[m, tc]);
                        acc = self.b.f(197, u, &[acc, m]);
                    }
                    self.set(d, acc);
                } else if op16 & 0xFFC0 == 0x5B00 || op16 & 0xFE00 == 0x4E00 || op16 & 0xFEC0 == 0x3600 || op16 & 0xFF80 == 0x5100 {
                    // XMAD
                    let c39 = self.get(bits(i, 39, 8));
                    let (b, c, high_b, mode, psl, merge) = if op16 & 0xFFC0 == 0x5B00 {
                        (self.get(bits(i, 20, 8)), c39, bits(i, 35, 1), bits(i, 50, 3), bits(i, 36, 1), bits(i, 37, 1))
                    } else if op16 & 0xFE00 == 0x4E00 {
                        let o = c32(self, bits(i, 20, 14) * 4); (self.cbuf_read(bits(i, 34, 5), o), c39, bits(i, 52, 1), bits(i, 50, 2), bits(i, 55, 1), bits(i, 56, 1))
                    } else if op16 & 0xFF80 == 0x5100 {
                        let o = c32(self, bits(i, 20, 14) * 4); let cv = self.cbuf_read(bits(i, 34, 5), o); (c39, cv, bits(i, 52, 1), bits(i, 50, 2), 0, 0)
                    } else { (c32(self, bits(i, 20, 16)), c39, 0, bits(i, 50, 3), bits(i, 36, 1), bits(i, 37, 1)) };
                    let half = |t: &mut T, v: u32, hi: bool, s: bool| -> u32 {
                        let (o, w) = (t.b.cu(if hi { 16 } else { 0 }), t.b.cu(16));
                        if s { let it = t.b.i32_t(); let e = t.b.f(202, it, &[v, o, w]); let u = t.uty(); t.b.f(124, u, &[e]) } else { let u = t.uty(); t.b.f(203, u, &[v, o, w]) }
                    };
                    let av = self.get(a);
                    let oa = half(self, av, bits(i, 53, 1) == 1, bits(i, 48, 1) == 1);
                    let ob = half(self, b, high_b == 1, bits(i, 49, 1) == 1);
                    let obr = half(self, b, high_b == 1, false);
                    let mut prod = self.b.f(132, u, &[oa, ob]);
                    if psl == 1 { let s = c32(self, 16); prod = self.b.f(196, u, &[prod, s]); }
                    let oc = match mode {
                        1 => { let m = c32(self, 0xFFFF); self.b.f(199, u, &[c, m]) }
                        2 => { let s = c32(self, 16); self.b.f(194, u, &[c, s]) }
                        4 => { let s = c32(self, 16); let sh = self.b.f(196, u, &[obr, s]); self.b.f(128, u, &[c, sh]) }
                        _ => c,
                    };
                    let mut r = self.b.f(128, u, &[prod, oc]);
                    if merge == 1 {
                        let m = c32(self, 0xFFFF); let lo = self.b.f(199, u, &[r, m]);
                        let s = c32(self, 16); let hi = self.b.f(196, u, &[obr, s]);
                        r = self.b.f(197, u, &[lo, hi]);
                    }
                    self.set(d, r);
                } else if op16 & 0xFF80 == 0x5A00 || op16 & 0xFF80 == 0x4A00 || op16 & 0xFE80 == 0x3400 || op16 & 0xFF80 == 0x5200 {
                    // IMAD
                    let c39 = self.get(bits(i, 39, 8));
                    let (b, c) = if op16 & 0xFF80 == 0x5200 { let o = c32(self, bits(i, 20, 14) * 4); (c39, self.cbuf_read(bits(i, 34, 5), o)) }
                        else if op16 & 0xFE80 == 0x3400 { (c32(self, Self::imm_i(i)), c39) } else { (self.ib(i), c39) };
                    let av = self.get(a);
                    let p = if bits(i, 54, 1) == 1 {
                        let st = self.b.ty(30, &[u, u]);
                        let signed = bits(i, 48, 1) == 1 || bits(i, 53, 1) == 1;
                        let m = self.b.f(if signed { 152 } else { 151 }, st, &[av, b]);
                        self.b.f(81, u, &[m, 1])
                    } else { self.b.f(132, u, &[av, b]) };
                    let p = self.ineg_if(p, bits(i, 51, 1) == 1);
                    let c = self.ineg_if(c, bits(i, 52, 1) == 1);
                    let r = self.b.f(128, u, &[p, c]); self.set(d, r);
                } else if op16 & 0xFFF8 == 0xF0C8 {
                    let z = c32(self, 0); self.set(d, z);
                } else if op16 & 0xFFF8 == 0x5090 {
                    let pa = self.pred(bits(i, 12, 3)); let pa = if bits(i, 15, 1) == 1 { self.not(pa) } else { pa };
                    let pb = self.pred(bits(i, 29, 3)); let pb = if bits(i, 32, 1) == 1 { self.not(pb) } else { pb };
                    let r = match bits(i, 24, 2) { 0 => self.b.f(167, bt, &[pa, pb]), 1 => self.b.f(166, bt, &[pa, pb]), _ => self.b.f(165, bt, &[pa, pb]) };
                    self.setp(i, r);
                } else {
                    return unknown();
                }
            }
        }
        Ok(())
    }

    fn guard(&mut self, i: u64) -> Option<u32> {
        let pg = bits(i, 16, 3);
        let neg = bits(i, 19, 1) == 1;
        if pg == 7 && !neg { return None; }
        let p = self.pred(pg);
        Some(if neg { self.not(p) } else { p })
    }

    fn set_pc(&mut self, v: u32) { self.b.store(self.pc_var, v); }

    /// stack push / pop (single-thread semantics, like the interpreter)
    fn push(&mut self, s: usize, val: u32) {
        let u = self.uty();
        let (arr, sp) = self.stacks[s];
        let spv = self.b.load(u, sp);
        let p = self.b.ptr(PRIVATE, u);
        let e = self.b.f(65, p, &[arr, spv]);
        self.b.store(e, val);
        let one = self.b.cu(1);
        let n = self.b.f(128, u, &[spv, one]);
        let m = self.b.cu(15);
        let n = self.b.ext(u, 38, &[n, m]);
        self.b.store(sp, n);
    }
    fn top(&mut self, s: usize, pop: bool) -> u32 {
        let u = self.uty();
        let (arr, sp) = self.stacks[s];
        let spv = self.b.load(u, sp);
        let one = self.b.cu(1);
        let n = self.b.f(130, u, &[spv, one]);
        let m = self.b.cu(15);
        let n = self.b.ext(u, 38, &[n, m]);
        if pop { self.b.store(sp, n); }
        let p = self.b.ptr(PRIVATE, u);
        let e = self.b.f(65, p, &[arr, n]);
        self.b.load(u, e)
    }

    /// Runs `body` only when `cond` holds.
    fn if_then(&mut self, cond: Option<u32>, body: impl FnOnce(&mut T) -> Result<(), String>) -> Result<(), String> {
        let Some(c) = cond else { return body(self) };
        let (t, m) = (self.b.id(), self.b.id());
        self.b.fv(247, &[m, 0]);
        self.b.fv(250, &[c, t, m]);
        self.b.label(t);
        body(self)?;
        self.b.branch(m);
        self.b.label(m);
        Ok(())
    }
}

/// Translates a Maxwell program (instructions after the 0x50-byte header) to SPIR-V.
pub fn translate(code: &[u64], stage: Stage) -> Result<(Vec<u32>, Iface), String> {
    let mut b = B::new();
    let void = b.void();
    let fnty = b.ty(33, &[void]);
    let u = b.u32_t();
    let bt = b.bool_t();
    let v4 = b.vec4();
    let pc_var = b.var(PRIVATE, u);
    let arr16 = { let n = b.cu(16); b.ty(28, &[u, n]) };
    let mut stacks = [(0, 0); 3];
    for s in &mut stacks { *s = (b.var(PRIVATE, arr16), b.var(PRIVATE, u)); }
    let mut t = T {
        b, stage, iface: Iface::default(), regs: HashMap::new(), preds: HashMap::new(), pc_var, stacks,
        in_vars: HashMap::new(), out_vars: HashMap::new(), position: 0, frag_coord: 0, frag_out: 0,
        cbuf_vars: HashMap::new(), tex_vars: Vec::new(), interface: Vec::new(), merge_label: 0, sw_merge: 0,
    };
    let _ = bt;
    match stage {
        Stage::Vertex => {
            t.position = t.b.var(3, v4);
            t.b.decorate(t.position, &[11, 0]); // BuiltIn Position
            t.interface.push(t.position);
        }
        Stage::Fragment => {
            t.frag_coord = t.b.var(1, v4);
            t.b.decorate(t.frag_coord, &[11, 15]); // BuiltIn FragCoord
            t.interface.push(t.frag_coord);
            t.frag_out = t.b.var(3, v4);
            t.b.decorate(t.frag_out, &[30, 0]);
            t.interface.push(t.frag_out);
        }
    }

    // ---- basic blocks
    let n = code.len();
    let is_instr = |pc: usize| pc % 4 != 0 && pc < n;
    let mut leaders = BTreeSet::new();
    leaders.insert(1usize);
    for pc in 0..n {
        if !is_instr(pc) { continue; }
        let k = classify(code[pc], pc);
        let next = if (pc + 1) % 4 == 0 { pc + 2 } else { pc + 1 };
        match k {
            Kind::Plain => {}
            Kind::Push(_, tg) => { leaders.insert(tg); }
            Kind::Bra(tg) => { leaders.insert(tg); leaders.insert(next); }
            _ => { leaders.insert(next); }
        }
    }
    // reachability from the entry (data after the program must not be translated)
    let mut reach = vec![false; n];
    let mut work = vec![1usize];
    while let Some(pc) = work.pop() {
        if !is_instr(pc) || reach[pc] { continue; }
        reach[pc] = true;
        let i = code[pc];
        let next = if (pc + 1) % 4 == 0 { pc + 2 } else { pc + 1 };
        let predicated = !(bits(i, 16, 3) == 7 && bits(i, 19, 1) == 0);
        match classify(i, pc) {
            Kind::Plain | Kind::Sync | Kind::Brk | Kind::Cont => work.push(next),
            Kind::Push(_, tg) => { work.push(next); work.push(tg); }
            Kind::Bra(tg) => { work.push(tg); if predicated { work.push(next); } }
            Kind::Exit | Kind::Kil => { if predicated { work.push(next); } }
        }
    }
    let leaders: Vec<usize> = leaders.into_iter().filter(|&l| is_instr(l) && reach[l]).collect();
    let labels: HashMap<usize, u32> = leaders.iter().map(|&l| (l, t.b.id())).collect();

    // ---- function
    let main = t.b.id();
    t.b.fv(54, &[void, main, 0, fnty]);
    let (entry, header, body, cont, merge, sw_merge, default) =
        (t.b.id(), t.b.id(), t.b.id(), t.b.id(), t.b.id(), t.b.id(), t.b.id());
    t.merge_label = merge;
    t.sw_merge = sw_merge;
    t.b.label(entry);
    let first = t.b.cu(1);
    t.b.store(pc_var, first);
    if stage == Stage::Vertex {
        // default position (0,0,0,1)
        let (z, o) = (t.b.cf(0.0), t.b.cf(1.0));
        let c = t.b.id();
        op(&mut t.b.s.globals, 44, &[v4, c, z, z, z, o]);
        t.b.store(t.position, c);
    }
    t.b.branch(header);
    t.b.label(header);
    t.b.fv(246, &[merge, cont, 0]);
    t.b.branch(body);
    t.b.label(body);
    let pcv = t.b.load(u, pc_var);
    t.b.fv(247, &[sw_merge, 0]);
    let mut sw = vec![pcv, default];
    for &l in &leaders { sw.push(l as u32); sw.push(labels[&l]); }
    t.b.fv(251, &sw);
    t.b.label(default);
    t.b.branch(merge); // unknown pc: stop

    for (bi, &start) in leaders.iter().enumerate() {
        let end = leaders.get(bi + 1).copied().unwrap_or(n);
        t.b.label(labels[&start]);
        let mut pc = start;
        let mut terminated = false;
        while pc < end {
            if !is_instr(pc) { pc += 1; continue; }
            if !reach[pc] { break; }
            let i = code[pc];
            let next = if (pc + 1) % 4 == 0 { pc + 2 } else { pc + 1 };
            let kind = classify(i, pc);
            let g = if matches!(kind, Kind::Push(..)) { None } else { t.guard(i) };
            match kind {
                Kind::Plain => t.if_then(g, |t| t.instr(i))?,
                Kind::Push(s, tg) => { let v = t.b.cu(tg as u32); t.push(s as usize, v); }
                Kind::Bra(tg) => {
                    let (a, bb) = (t.b.cu(tg as u32), t.b.cu(next as u32));
                    let v = match g { Some(c) => t.b.f(169, u, &[c, a, bb]), None => a };
                    t.set_pc(v);
                    t.b.branch(sw_merge);
                    terminated = true;
                }
                Kind::Sync | Kind::Brk | Kind::Cont => {
                    let s = match kind { Kind::Sync => 0, Kind::Brk => 1, _ => 2 };
                    let nx = t.b.cu(next as u32);
                    t.set_pc(nx);
                    t.if_then(g, |t| { let v = t.top(s, kind != Kind::Cont); t.set_pc(v); Ok(()) })?;
                    t.b.branch(sw_merge);
                    terminated = true;
                }
                Kind::Exit | Kind::Kil => {
                    let nx = t.b.cu(next as u32);
                    t.set_pc(nx);
                    let (yes, no) = (t.b.id(), t.b.id());
                    let c = g.unwrap_or_else(|| t.b.cbool(true));
                    t.b.fv(247, &[no, 0]);
                    t.b.fv(250, &[c, yes, no]);
                    t.b.label(yes);
                    if kind == Kind::Kil { t.b.fv(252, &[]); } else { t.b.branch(merge); }
                    t.b.label(no);
                    t.b.branch(sw_merge);
                    terminated = true;
                }
            }
            pc = next;
            if terminated { break; }
        }
        if !terminated {
            let nx = t.b.cu(end as u32);
            t.set_pc(nx);
            t.b.branch(sw_merge);
        }
    }
    t.b.label(sw_merge);
    t.b.branch(cont);
    t.b.label(cont);
    t.b.branch(header);
    t.b.label(merge);
    if stage == Stage::Fragment {
        // color output: r0..r3
        let mut comps = vec![v4];
        let c = t.b.id();
        for k in 0..4 { let x = t.getf(k); comps.push(x); }
        let mut a = vec![comps[0], c];
        a.extend_from_slice(&comps[1..]);
        op(&mut t.b.s.func, 80, &a);
        t.b.store(t.frag_out, c);
    }
    t.b.fv(253, &[]);
    t.b.fv(56, &[]);

    // ---- entry point
    let model = if stage == Stage::Vertex { 0 } else { 4 };
    let mut ep = vec![model, main];
    ep.extend(string_words("main"));
    ep.extend(t.interface.iter().copied());
    // SPIR-V 1.4+ lists all globals; 1.3 lists only Input/Output: filter to those
    let io: Vec<u32> = t.interface.clone();
    let _ = io;
    op(&mut t.b.s.entry, 15, &ep);
    if stage == Stage::Fragment { op(&mut t.b.s.modes, 16, &[main, 7]); }
    let iface = t.iface.clone();
    Ok((t.b.finish(), iface))
}
