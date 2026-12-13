//! GPU (NVIDIA Maxwell GM20B) emulation: GPU virtual address space, GPFIFO / pushbuffer
//! processing and the first 3D-engine operations (render target clear, semaphores).
use crate::mem::Memory;

/// Maxwell B 3D engine class.
pub const MAXWELL_3D: u32 = 0xB197;

// 3D engine method indices (byte offset / 4).
const RT0_ADDRESS_HIGH: usize = 0x200; // RenderTarget[i] at 0x800 + i*0x40 bytes
const RT_STRIDE: usize = 0x10;
const CLEAR_COLOR: usize = 0x360; // 0xD80: R, G, B, A floats
const CLEAR_SURFACE: usize = 0x674; // 0x19D0
const SEMAPHORE_ADDRESS_HIGH: usize = 0x6C0; // 0x1B00: high, low, payload, trigger

pub struct Gpu {
    /// GPU VA mappings: (gpu_va, size, cpu_addr)
    pub maps: Vec<(u64, u64, u64)>,
    next_va: u64,
    /// Bound engine class per subchannel.
    subch: [u32; 8],
    regs3d: Vec<u32>,
    pub syncpts: Vec<u32>,
    pub clears: u64,
    pub methods: u64,
    pub macros: u64,
    pub log: bool,
    // Maxwell Macro Engine (MME): uploaded programs and their start addresses.
    mme_code: Vec<u32>,
    mme_code_ptr: usize,
    mme_start: Vec<u32>,
    mme_start_ptr: usize,
    pending_macro: Option<(usize, Vec<u32>)>,
}

impl Gpu {
    pub fn new() -> Self {
        Gpu { maps: Vec::new(), next_va: 0x4_0000_0000, subch: [0; 8], regs3d: vec![0; 0x1000], syncpts: vec![0; 192],
            clears: 0, methods: 0, macros: 0, log: false,
            mme_code: vec![0; 0x2000], mme_code_ptr: 0, mme_start: vec![0; 0x80], mme_start_ptr: 0, pending_macro: None }
    }

    pub fn alloc_va(&mut self, size: u64, align: u64) -> u64 {
        let align = align.max(0x1000);
        let va = (self.next_va + align - 1) & !(align - 1);
        self.next_va = va + size.max(0x1000);
        va
    }

    pub fn map(&mut self, va: u64, size: u64, cpu: u64) {
        self.maps.retain(|&(v, s, _)| v + s <= va || v >= va + size);
        self.maps.push((va, size, cpu));
    }

    pub fn unmap(&mut self, va: u64) {
        self.maps.retain(|&(v, _, _)| v != va);
    }

    pub fn translate(&self, va: u64) -> Option<u64> {
        self.maps.iter().find(|&&(v, s, _)| va >= v && va < v + s).map(|&(v, _, c)| c + (va - v))
    }

    /// Execute GPFIFO entries (each: gpu va of a pushbuffer | length in words << 42).
    pub fn submit(&mut self, mem: &mut Memory, entries: &[u64]) {
        for &e in entries {
            let va = e & 0xFF_FFFF_FFFC;
            let len = ((e >> 42) & 0x1F_FFFF) as usize;
            let Some(cpu) = self.translate(va) else {
                if self.log { eprintln!("[gpu] pushbuffer at unmapped va {va:#x}"); }
                continue;
            };
            let mut words = vec![0u8; len * 4];
            if mem.read(cpu, &mut words).is_err() {
                continue;
            }
            let w: Vec<u32> = words.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
            self.run_pushbuffer(mem, &w);
        }
    }

    fn run_pushbuffer(&mut self, mem: &mut Memory, w: &[u32]) {
        let mut i = 0;
        while i < w.len() {
            let hdr = w[i];
            i += 1;
            let op = hdr >> 29;
            let count = ((hdr >> 16) & 0x1FFF) as usize;
            let sub = ((hdr >> 13) & 7) as usize;
            let method = (hdr & 0xFFF) as usize;
            match op {
                1 => {
                    for k in 0..count.min(w.len() - i) { self.call(mem, sub, method + k, w[i + k]); }
                    i += count;
                }
                3 => {
                    for k in 0..count.min(w.len() - i) { self.call(mem, sub, method, w[i + k]); }
                    i += count;
                }
                4 => self.call(mem, sub, method, count as u32), // immediate data in the count field
                5 => {
                    for k in 0..count.min(w.len() - i) { self.call(mem, sub, method + k.min(1), w[i + k]); }
                    i += count;
                }
                _ => {} // op 0/2/6/7: unused or NOP in practice
            }
            self.flush_macro(mem);
        }
    }

    fn flush_macro(&mut self, mem: &mut Memory) {
        if let Some((idx, params)) = self.pending_macro.take() {
            let start = self.mme_start.get(idx).copied().unwrap_or(0) as usize;
            self.macros += 1;
            if self.log && std::env::var("GPU_TRACE").is_ok() {
                eprintln!("[mme] macro {idx} @ {start:#x} params {params:x?}");
            }
            let mut m = Mme { regs: [0; 8], carry: false, params, next_param: 0, method: 0, inc: 0 };
            m.run(self, mem, start);
        }
    }

    fn call(&mut self, mem: &mut Memory, sub: usize, method: usize, val: u32) {
        self.methods += 1;
        if method == 0 {
            self.subch[sub] = val & 0xFFFF;
            if self.log { eprintln!("[gpu] subchannel {sub} -> class {:#x}", val & 0xFFFF); }
            return;
        }
        if method < 0x40 {
            return; // host/FIFO methods (semaphores, syncpoint ops): completed immediately
        }
        if self.subch[sub] != MAXWELL_3D {
            return; // 2D, compute, copy, inline-to-memory engines: not yet
        }
        if method >= 0xE00 {
            // Macro call: even method starts a call (first parameter), odd method appends parameters.
            let idx = (method - 0xE00) / 2;
            if method & 1 == 0 {
                self.flush_macro(mem);
                self.pending_macro = Some((idx, vec![val]));
            } else if let Some((_, p)) = self.pending_macro.as_mut() {
                p.push(val);
            }
            return;
        }
        self.flush_macro(mem);
        self.method_3d(mem, method, val);
    }

    /// A 3D-engine register write (from the pushbuffer or from a macro).
    fn method_3d(&mut self, mem: &mut Memory, method: usize, val: u32) {
        match method {
            0x45 => self.mme_code_ptr = val as usize,
            0x46 => {
                if let Some(w) = self.mme_code.get_mut(self.mme_code_ptr) { *w = val; }
                self.mme_code_ptr += 1;
            }
            0x47 => self.mme_start_ptr = val as usize,
            0x48 => {
                if let Some(w) = self.mme_start.get_mut(self.mme_start_ptr) { *w = val; }
                self.mme_start_ptr += 1;
            }
            _ => {}
        }
        if method < self.regs3d.len() {
            self.regs3d[method] = val;
        }
        if self.log && std::env::var("GPU_TRACE").is_ok() {
            eprintln!("[gpu3d] {:#06x} = {:#010x}", method * 4, val);
        }
        match method {
            CLEAR_SURFACE => self.clear(mem, val),
            m if m == SEMAPHORE_ADDRESS_HIGH + 3 => self.semaphore(mem, val),
            _ => {}
        }
    }

    fn semaphore(&mut self, mem: &mut Memory, ctl: u32) {
        let r = &self.regs3d;
        let va = ((r[SEMAPHORE_ADDRESS_HIGH] as u64 & 0xFF) << 32) | r[SEMAPHORE_ADDRESS_HIGH + 1] as u64;
        let payload = r[SEMAPHORE_ADDRESS_HIGH + 2];
        if let Some(cpu) = self.translate(va) {
            let _ = mem.write_n(cpu, 4, payload as u64);
            if ctl & (1 << 16) == 0 {
                // long form: payload + 64-bit timestamp
                let _ = mem.write_n(cpu + 8, 8, 0);
            }
        }
    }

    fn clear(&mut self, mem: &mut Memory, ctl: u32) {
        let rt = ((ctl >> 6) & 0xF) as usize;
        if ctl & 0x3C == 0 {
            return; // depth/stencil only
        }
        let base = RT0_ADDRESS_HIGH + rt * RT_STRIDE;
        let r = &self.regs3d;
        let va = ((r[base] as u64 & 0xFF) << 32) | r[base + 1] as u64;
        let (width, height, format, tile) = (r[base + 2], r[base + 3], r[base + 4], r[base + 5]);
        let col: Vec<f32> = (0..4).map(|k| f32::from_bits(r[CLEAR_COLOR + k])).collect();
        let to8 = |f: f32| (f.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let px: [u8; 4] = match format {
            // A8B8G8R8 unorm/srgb: bytes R, G, B, A
            0xD5 | 0xD6 => [to8(col[0]), to8(col[1]), to8(col[2]), to8(col[3])],
            // A8R8G8B8: bytes B, G, R, A
            0xCF | 0xD0 => [to8(col[2]), to8(col[1]), to8(col[0]), to8(col[3])],
            _ => [to8(col[0]), to8(col[1]), to8(col[2]), to8(col[3])],
        };
        let Some(cpu) = self.translate(va) else { return };
        let linear = tile & 0x1000 != 0;
        let bytes = if linear {
            width as usize * height as usize // width holds the pitch in bytes for linear targets
        } else {
            let bh = 8usize << ((tile >> 4) & 0xF);
            let pitch = (width as usize * 4 + 63) & !63;
            pitch * ((height as usize + bh - 1) / bh * bh)
        };
        let line: Vec<u8> = px.iter().copied().cycle().take(0x10000).collect();
        let mut off = 0;
        while off < bytes {
            let n = (bytes - off).min(line.len());
            if mem.write(cpu + off as u64, &line[..n]).is_err() {
                break;
            }
            off += n;
        }
        self.clears += 1;
        if self.log {
            eprintln!("[gpu] clear rt{rt} va {va:#x} {width}x{height} fmt {format:#x} color {col:?}");
        }
    }
}

/// Maxwell Macro Engine interpreter (one macro invocation).
struct Mme {
    regs: [u32; 8],
    carry: bool,
    params: Vec<u32>,
    next_param: usize,
    method: u32, // current method address (bits 0-11)
    inc: u32,    // method increment (bits 12-17 of the method register)
}

impl Mme {
    fn reg(&self, r: u32) -> u32 { if r == 0 { 0 } else { self.regs[r as usize] } }
    fn set(&mut self, r: u32, v: u32) { if r != 0 { self.regs[r as usize] = v; } }
    fn fetch(&mut self) -> u32 {
        let v = self.params.get(self.next_param).copied().unwrap_or(0);
        self.next_param += 1;
        v
    }
    fn set_method(&mut self, v: u32) {
        self.method = v & 0xFFF;
        self.inc = (v >> 12) & 0x3F;
    }
    fn send(&mut self, gpu: &mut Gpu, mem: &mut Memory, v: u32) {
        gpu.methods += 1;
        let m = self.method as usize;
        if m < gpu.regs3d.len() { gpu.regs3d[m] = v; }
        gpu.method_3d(mem, m, v);
        self.method = (self.method + self.inc) & 0xFFF;
    }

    fn run(&mut self, gpu: &mut Gpu, mem: &mut Memory, start: usize) {
        self.regs[1] = self.fetch();
        let mut pc = start;
        let mut delayed: Option<usize> = None;
        let mut steps = 0;
        loop {
            steps += 1;
            if steps > 1_000_000 { eprintln!("[mme] runaway macro at {start:#x} params {:x?} code {:08x?}", &self.params[..self.params.len().min(4)], &gpu.mme_code[start..start + 24]); break; } // runaway macro guard
            let (cont, next, new_delay) = self.step(gpu, mem, pc, delayed.take(), false);
            if !cont { break; }
            pc = next;
            delayed = new_delay;
        }
    }

    /// Executes one instruction at `pc`. Returns (continue, next pc, pending delayed branch).
    fn step(&mut self, gpu: &mut Gpu, mem: &mut Memory, pc: usize, delayed: Option<usize>, in_delay: bool) -> (bool, usize, Option<usize>) {
        let op = gpu.mme_code.get(pc).copied().unwrap_or(0);
        let mut next = delayed.unwrap_or(pc + 1);
        let operation = op & 7;
        let result_op = (op >> 4) & 7;
        let exit = (op >> 7) & 1 == 1;
        let dst = (op >> 8) & 7;
        let src_a = (op >> 11) & 7;
        let src_b = (op >> 14) & 7;
        let imm = ((op as i32) >> 14) as u32; // signed 18-bit immediate
        let bf_src = (op >> 17) & 0x1F;
        let bf_size = (op >> 22) & 0x1F;
        let bf_dst = (op >> 27) & 0x1F;
        let mask = |n: u32| if n >= 32 { u32::MAX } else { (1u32 << n) - 1 };
        let result = match operation {
            0 => {
                let (a, b) = (self.reg(src_a), self.reg(src_b));
                match (op >> 17) & 0x1F {
                    0 => { let r = a as u64 + b as u64; self.carry = r >> 32 != 0; r as u32 }
                    1 => { let r = a as u64 + b as u64 + self.carry as u64; self.carry = r >> 32 != 0; r as u32 }
                    2 => { let r = (a as u64).wrapping_sub(b as u64); self.carry = r < 0x1_0000_0000; r as u32 }
                    3 => { let r = (a as u64).wrapping_sub(b as u64).wrapping_sub((!self.carry) as u64); self.carry = r < 0x1_0000_0000; r as u32 }
                    8 => a ^ b,
                    9 => a | b,
                    10 => a & b,
                    11 => a & !b,
                    12 => !(a & b),
                    _ => 0,
                }
            }
            1 => self.reg(src_a).wrapping_add(imm),
            2 => {
                let mut d = self.reg(src_a);
                let src = (self.reg(src_b) >> bf_src) & mask(bf_size);
                d &= !(mask(bf_size).checked_shl(bf_dst).unwrap_or(0));
                d | src.checked_shl(bf_dst).unwrap_or(0)
            }
            3 => {
                let sh = self.reg(src_a);
                ((self.reg(src_b).checked_shr(sh).unwrap_or(0)) & mask(bf_size)).checked_shl(bf_dst).unwrap_or(0)
            }
            4 => {
                let sh = self.reg(src_a);
                ((self.reg(src_b) >> bf_src) & mask(bf_size)).checked_shl(sh).unwrap_or(0)
            }
            5 => {
                let m = self.reg(src_a).wrapping_add(imm) as usize;
                // 0xD00: status of the last firmware (priv register) access; macros poll it until it reads 1 (done).
                if m == 0xD00 { 1 } else { gpu.regs3d.get(m).copied().unwrap_or(0) }
            }
            7 => {
                let v = self.reg(src_a);
                let not_zero = (op >> 4) & 1 == 1;
                let annul = (op >> 5) & 1 == 1;
                let taken = if not_zero { v != 0 } else { v == 0 };
                if taken {
                    let target = (pc as i64 + imm as i32 as i64) as usize;
                    if annul {
                        return (true, target, None);
                    }
                    // execute the delay slot, then jump
                    let (c, _, _) = self.step(gpu, mem, pc + 1, None, true);
                    return (c, target, None);
                }
                if exit && !in_delay {
                    let (_c, _, _) = self.step(gpu, mem, next, None, true);
                    return (false, next, None);
                }
                return (true, next, None);
            }
            _ => 0,
        };
        if operation != 7 {
            match result_op {
                0 => { let p = self.fetch(); self.set(dst, p); }
                1 => self.set(dst, result),
                2 => { self.set(dst, result); self.set_method(result); }
                3 => { let p = self.fetch(); self.set(dst, p); self.send(gpu, mem, result); }
                4 => { self.set(dst, result); self.send(gpu, mem, result); }
                5 => { let p = self.fetch(); self.set(dst, p); self.set_method(result); }
                6 => { self.set(dst, result); self.set_method(result); let p = self.fetch(); self.send(gpu, mem, p); }
                _ => { self.set(dst, result); self.set_method(result); self.send(gpu, mem, (result >> 12) & 0x3F); }
            }
        }
        if exit && !in_delay {
            // the instruction after an exit (delay slot) still executes
            let (_c, _, _) = self.step(gpu, mem, next, None, true);
            return (false, next, None);
        }
        if in_delay {
            next = pc + 1;
        }
        (true, next, None)
    }
}
