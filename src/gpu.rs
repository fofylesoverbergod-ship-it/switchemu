//! GPU (NVIDIA Maxwell GM20B) emulation: GPU virtual address space, GPFIFO / pushbuffer
//! processing and the first 3D-engine operations (render target clear, semaphores).
use crate::mem::Memory;

/// Maxwell B 3D engine class.
pub const MAXWELL_3D: u32 = 0xB197;
/// Maxwell DMA copy engine class.
pub const DMA_COPY: u32 = 0xB0B5;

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
    /// inline-to-memory engine registers (methods 0x60..0x6D) and write cursor
    i2m: [u32; 0x10],
    i2m_pos: u64,
    regs3d: Vec<u32>,
    regs_dma: Vec<u32>,
    pub syncpts: Vec<u32>,
    pub clears: u64,
    pub methods: u64,
    pub macros: u64,
    pub draws: u64,
    pub copies: u64,
    pub vk: Option<crate::vk::Vk>,
    rt_bh: usize,
    spv_cache: std::collections::HashMap<u64, Result<(Vec<u32>, crate::spirv::Iface), String>>,
    indexed: bool,
    /// Depth buffers kept host-side, keyed by zeta GPU address (one f32 per pixel).
    depth: std::collections::HashMap<u64, (usize, Vec<f32>)>,
    pub shader_errors: Vec<String>,
    /// Bound constant buffers per stage: (gpu va, size)
    pub cbufs: [[(u64, u32); 18]; 5],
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
        Gpu { maps: Vec::new(), next_va: 0x4_0000_0000, subch: [0; 8], i2m: [0; 0x10], i2m_pos: 0, regs3d: vec![0; 0x1000], regs_dma: vec![0; 0x800], syncpts: vec![0; 192],
            clears: 0, methods: 0, macros: 0, draws: 0, copies: 0, vk: None, rt_bh: 1, spv_cache: Default::default(), indexed: false, depth: Default::default(), shader_errors: Vec::new(), cbufs: [[(0, 0); 18]; 5], log: false,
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
        self.flush(mem);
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
        if self.subch[sub] == DMA_COPY {
            if method < self.regs_dma.len() { self.regs_dma[method] = val; }
            if self.log && std::env::var("GPU_TRACE").is_ok() { eprintln!("[dma] {:#06x} = {:#010x}", method * 4, val); }
            if method == 0xC0 { self.dma_launch(mem, val); }
            return;
        }
        if (0x60..=0x6D).contains(&method) && matches!(self.subch[sub], MAXWELL_3D | 0xA140 | 0xB1C0) {
            self.flush_macro(mem);
            self.i2m_method(mem, method, val);
            return;
        }
        if self.subch[sub] != MAXWELL_3D {
            return; // 2D, compute engines: not yet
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

    /// Inline-to-memory: LAUNCH_DMA (0x6C) starts a transfer, LOAD_INLINE_DATA (0x6D) streams
    /// the bytes into a pitch-linear or block-linear destination. Used to upload shaders/buffers.
    fn i2m_method(&mut self, mem: &mut Memory, method: usize, val: u32) {
        let r = &mut self.i2m;
        r[method - 0x60] = val;
        if method == 0x6C {
            self.i2m_pos = 0;
            return;
        }
        if method != 0x6D { return; }
        let r = self.i2m;
        let (line_len, lines) = (r[0] as u64, r[1].max(1) as u64);
        let dst = ((r[2] as u64 & 0xFF) << 32) | r[3] as u64;
        let pitch_layout = r[0xC] & 1 != 0;
        let total = line_len * lines;
        for k in 0..4u64 {
            let p = self.i2m_pos + k;
            if p >= total || line_len == 0 { break; }
            let (y, x) = (p / line_len, p % line_len);
            let (x, y) = if pitch_layout { (x, y) } else { (x + r[0xA] as u64, y + r[0xB] as u64) };
            let off = if pitch_layout {
                y * r[4] as u64 + x
            } else {
                let bh = 1u64 << ((r[5] >> 4) & 0xF);
                let gobs_x = (r[6] as u64).max(line_len).div_ceil(64);
                (y / (8 * bh)) * gobs_x * bh * 512 + (x / 64) * bh * 512 + ((y % (8 * bh)) / 8) * 512
                    + ((x % 64) / 32) * 256 + ((y % 8) / 2) * 64 + ((x % 32) / 16) * 32 + (y % 2) * 16 + (x % 16)
            };
            if let Some(c) = self.translate(dst + off) {
                let _ = mem.write_n(c, 1, ((val >> (8 * k)) & 0xFF) as u64);
            }
        }
        self.i2m_pos += 4;
    }

    /// A 3D-engine register write (from the pushbuffer or from a macro).
    fn method_3d(&mut self, mem: &mut Memory, method: usize, val: u32) {
        match method {
            0x45 => self.mme_code_ptr = val as usize,
            0x46 => {
                if let Some(w) = self.mme_code.get_mut(self.mme_code_ptr) { *w = val; }
                self.mme_code_ptr += 1;
            }
            0x8E4..=0x8F3 => {
                // CB_DATA: write into the current constant buffer at CB_POS, then advance
                let va = ((self.regs3d[0x8E1] as u64 & 0xFF) << 32) | self.regs3d[0x8E2] as u64;
                let pos = self.regs3d[0x8E3];
                if let Some(cpu) = self.translate(va + pos as u64) { let _ = mem.write_n(cpu, 4, val as u64); }
                self.regs3d[0x8E3] = pos + 4;
                return;
            }
            0x904..=0x924 if (method - 0x904) % 8 == 0 => {
                // CB_BIND(stage): valid bit 0, index bits 4-8
                let stage = (method - 0x904) / 8;
                let idx = ((val >> 4) & 0x1F) as usize;
                if stage < 5 && idx < 18 {
                    let va = ((self.regs3d[0x8E1] as u64 & 0xFF) << 32) | self.regs3d[0x8E2] as u64;
                    self.cbufs[stage][idx] = if val & 1 != 0 { (va, self.regs3d[0x8E0]) } else { (0, 0) };
                }
            }
            0x5F8 => self.indexed = true,  // index buffer count: next draw is indexed
            0x35E => self.indexed = false, // vertex count: next draw is non-indexed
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
            0x585 => self.draw(mem),
            CLEAR_SURFACE => self.clear(mem, val),
            m if m == SEMAPHORE_ADDRESS_HIGH + 3 => self.semaphore(mem, val),
            _ => {}
        }
    }

    fn draw(&mut self, mem: &mut Memory) {
        use crate::shader::{self, Interp, Program, Thread};
        let r = self.regs3d.clone();
        let region = ((r[0x582] as u64 & 0xFF) << 32) | r[0x583] as u64;
        let load = |gpu: &Gpu, mem: &mut Memory, st: usize| -> Option<Program> {
            if r[0x800 + st * 0x10] & 1 == 0 { return None; }
            let cpu = gpu.translate(region + r[0x801 + st * 0x10] as u64 + 0x50)?;
            let mut b = vec![0u8; 0x2000];
            mem.read(cpu, &mut b).ok()?;
            let mut code: Vec<u64> = b.chunks(8).map(|q| u64::from_le_bytes(q.try_into().unwrap())).collect();
            // stop after the first EXIT that is followed only by padding
            if let Some(e) = code.iter().rposition(|&w| w >> 52 == 0xE30) { code.truncate(e + 1); }
            Some(Program { code })
        };
        let (Some(vs), Some(fs)) = (load(self, mem, 1), load(self, mem, 5)) else { return };
        if let Ok(dir) = std::env::var("SWITCHEMU_SPV_DUMP") {
            for (p, st, name) in [(&vs, crate::spirv::Stage::Vertex, "vs"), (&fs, crate::spirv::Stage::Fragment, "fs")] {
                match crate::spirv::translate(&p.code, st) {
                    Ok((words, _)) => {
                        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                        let h = p.code.iter().fold(0xcbf29ce484222325u64, |h, &w| (h ^ w).wrapping_mul(0x100000001b3));
                        let _ = std::fs::write(format!("{dir}/{name}_{h:016x}.spv"), bytes);
                    }
                    Err(e) => eprintln!("[spirv] {name}: {e}"),
                }
            }
        }
        let indexed = std::mem::take(&mut self.indexed);
        let topo = r[0x586] & 0xFFFF;
        self.draws += 1;
        // vertex ids in submission order
        let ids: Vec<u32> = if indexed {
            let ib = ((r[0x5F2] as u64 & 0xFF) << 32) | r[0x5F3] as u64;
            let isz: u64 = match r[0x5F6] { 0 => 1, 1 => 2, _ => 4 };
            let (first, count) = (r[0x5F7] as u64, r[0x5F8] as u64);
            let base = r[0x50D];
            (first..first + count).filter_map(|k| {
                let c = self.translate(ib + k * isz)?;
                Some((mem.read_n(c, isz as usize).ok()? as u32).wrapping_add(base))
            }).collect()
        } else {
            (r[0x35D]..r[0x35D] + r[0x35E]).collect()
        };
        // --- Vulkan path: translate both shaders (cached); fall back to software on any failure
        let hash = |p: &Program| p.code.iter().fold(0xcbf29ce484222325u64, |h, &w| (h ^ w).wrapping_mul(0x100000001b3));
        let (vs_key, fs_key) = (hash(&vs), hash(&fs) ^ 1);
        let mut use_vk = self.vk.is_some() && r[0x204] == 0xD5 && matches!(topo, 0 | 1 | 3 | 4 | 5 | 6);
        if use_vk {
            for (key, prog, st) in [(vs_key, &vs, crate::spirv::Stage::Vertex), (fs_key, &fs, crate::spirv::Stage::Fragment)] {
                let e = self.spv_cache.entry(key).or_insert_with(|| crate::spirv::translate(&prog.code, st));
                if let Err(err) = e {
                    let msg = format!("{err}");
                    if self_report(&mut self.shader_errors, &msg) { eprintln!("[vk] shader not translatable, using software: {msg}"); }
                    use_vk = false;
                }
            }
        }
        if !use_vk { self.flush(mem); }
        // --- vertex stage
        let mut cb = CbufReader { gpu: self, mem: &mut *mem, stage: 0 };
        let mut verts: Vec<Thread> = Vec::new();
        let mut cache: std::collections::HashMap<u32, usize> = Default::default();
        let mut order: Vec<usize> = Vec::with_capacity(ids.len());
        for &v in &ids {
            if let Some(&k) = cache.get(&v) { order.push(k); continue; }
            cache.insert(v, verts.len());
            order.push(verts.len());
            let mut t = Thread::new();
            t.vertex_id = v;
            for a in 0..32 {
                let fmt = r[0x458 + a];
                if fmt & 0x40 != 0 { continue; } // constant attribute
                let buf = (fmt & 0x1F) as usize;
                let off = (fmt >> 7) & 0x3FFF;
                let size = (fmt >> 21) & 0x3F;
                let ty = (fmt >> 27) & 7;
                let n = match size { 0x01 => 4, 0x02 => 3, 0x03 => 4, 0x04 => 2, 0x0F => 2, 0x12 => 1, 0x1B => 1, 0x0A => 4, 0x0B => 2, 0x0D => 2, 0x13 => 4, 0x15 => 2, 0x1D => 1, _ => 0 };
                let cfg = r[0x700 + buf * 4];
                if cfg & 0x1000 == 0 { continue; }
                let stride = (cfg & 0xFFF) as u64;
                let base = ((r[0x701 + buf * 4] as u64 & 0xFF) << 32) | r[0x702 + buf * 4] as u64;
                let Some(cpu) = cb.gpu.translate(base + v as u64 * stride + off as u64) else { continue };
                for k in 0..n {
                    let val = match (size, ty) {
                        (0x01 | 0x02 | 0x04 | 0x12, 7) => f32::from_bits(cb.mem.read_n(cpu + 4 * k as u64, 4).unwrap_or(0) as u32),
                        (0x01 | 0x02 | 0x04 | 0x12, _) => cb.mem.read_n(cpu + 4 * k as u64, 4).unwrap_or(0) as u32 as f32,
                        // 8-bit components (R8G8B8A8, R8G8, R8, A8B8G8R8): type 1 SNORM, 2 UNORM, 3 SINT, 4 UINT, 5 USCALED, 6 SSCALED
                        (0x0A | 0x1D | 0x0D | 0x0B, t) => {
                            let v = cb.mem.read_n(cpu + k as u64, 1).unwrap_or(0) as u8;
                            match t { 1 => ((v as i8) as f32 / 127.0).max(-1.0), 2 => v as f32 / 255.0, 3 | 6 => (v as i8) as f32, _ => v as f32 }
                        }
                        // 16-bit components (R16G16B16A16 0x03, R16G16 0x0F, R16 0x1B)
                        (0x03 | 0x0F | 0x1B, t) => {
                            let v = cb.mem.read_n(cpu + 2 * k as u64, 2).unwrap_or(0) as u16;
                            match t { 1 => ((v as i16) as f32 / 32767.0).max(-1.0), 2 => v as f32 / 65535.0, 3 | 6 => (v as i16) as f32, _ => v as f32 }
                        }
                        _ => cb.mem.read_n(cpu + k as u64, 1).unwrap_or(0) as f32,
                    };
                    t.attr_in[0x20 + a * 4 + k] = val;
                }
                if n < 4 { t.attr_in[0x20 + a * 4 + 3] = 1.0; }
            }
            if use_vk { verts.push(t); continue; }
            match shader::run(&vs, &mut t, None, &mut cb) {
                Ok(_) => {}
                Err(e) => { if self_report(&mut cb.gpu.shader_errors, &e) { eprintln!("[gpu] vertex shader: {e}"); } return; }
            }
            if std::env::var("GPU_VTX").is_ok() {
                eprintln!("[vtx] id {v} in {:?} pos {:?}", &t.attr_in[0x20..0x30], &t.attr_out[0x1C..0x20]);
                if v == ids[0] {
                    eprintln!("[vtx] attr fmts {:x?}", (0..6).map(|a| r[0x458 + a]).collect::<Vec<_>>());
                    eprintln!("[vtx] streams {:x?}", (0..3).map(|b| (r[0x700 + b * 4], r[0x701 + b * 4], r[0x702 + b * 4])).collect::<Vec<_>>());
                    eprintln!("[vtx] vs code {:x?}", &vs.code[..vs.code.len().min(40)]);
                }
            }
            verts.push(t);
        }
        if use_vk {
            if let Err(e) = self.draw_vk(mem, &r, &verts, &order, topo, vs_key, fs_key) {
                if self_report(&mut self.shader_errors, &e) { eprintln!("[vk] draw failed: {e}"); }
            }
            return;
        }
        let mut cb = CbufReader { gpu: self, mem: &mut *mem, stage: 0 };
        // --- primitive assembly (triangles, strips, fans)
        let n = order.len();
        let tris_idx: Vec<[usize; 3]> = match topo {
            4 => (0..n / 3).map(|i| [3 * i, 3 * i + 1, 3 * i + 2]).collect(),
            5 => (2..n).map(|i| if i % 2 == 0 { [i - 2, i - 1, i] } else { [i - 1, i - 2, i] }).collect(),
            6 => (2..n).map(|i| [0, i - 1, i]).collect(),
            _ => Vec::new(),
        };
        // near-plane clipping (w > eps) in clip space, then fan triangulation
        const EPS: f32 = 1e-5;
        let mut tris: Vec<[Box<[f32; 0x100]>; 3]> = Vec::new();
        for t3 in tris_idx {
            let poly: Vec<Box<[f32; 0x100]>> = t3.iter().map(|&k| Box::new(verts[order[k]].attr_out)).collect();
            let inside = |v: &[f32; 0x100]| v[0x1F] > EPS;
            let poly = if poly.iter().all(|v| inside(v)) { poly } else {
                let mut outp = Vec::new();
                for k in 0..poly.len() {
                    let (a, b) = (&poly[k], &poly[(k + 1) % poly.len()]);
                    if inside(a) { outp.push(a.clone()); }
                    if inside(a) != inside(b) {
                        let tt = (EPS - a[0x1F]) / (b[0x1F] - a[0x1F]);
                        let mut c = Box::new([0f32; 0x100]);
                        for j in 0..0x100 { c[j] = a[j] + (b[j] - a[j]) * tt; }
                        outp.push(c);
                    }
                }
                outp
            };
            for k in 2..poly.len() { tris.push([poly[0].clone(), poly[k - 1].clone(), poly[k].clone()]); }
        }
        if std::env::var_os("GPU_SUMMARY").is_some() {
            let vf = |k: usize| f32::from_bits(r[0x280 + k]);
            eprintln!("[draw] topo {topo} n {} idx {indexed} tris {} vp scale ({},{}) trans ({},{}) rt {:#x}{:08x} fmt {:#x} pos0 {:?} cull {:#x} blend {}",
                order.len(), tris.len(), vf(0), vf(1), vf(3), vf(4), r[0x200], r[0x201], r[0x204],
                verts.first().map(|v| v.attr_out[0x1C..0x20].to_vec()), if r[0x646] & 1 != 0 { r[0x648] } else { 0 }, r[0x4D8] & 1);
        }
        // culling: front face from window-space winding
        let cull = if r[0x646] & 1 != 0 { r[0x648] } else { 0 };
        let front_ccw = r[0x647] != 0x900;
        // blending for RT0
        let blend = r[0x4D8] & 1 != 0;
        let bf = |k: usize| r[0x780 + k];
        let (bop, bsrc, bdst, aop, asrc, adst) = (bf(1), bf(2), bf(3), bf(4), bf(5), bf(6));
        // render target 0
        let rt = 0x200;
        let rt_va = ((r[rt] as u64 & 0xFF) << 32) | r[rt + 1] as u64;
        let (w, h, tile) = (r[rt + 2] as i32, r[rt + 3] as i32, r[rt + 5]);
        let Some(rt_cpu) = cb.gpu.translate(rt_va) else { return };
        let bh = 1usize << ((tile >> 4) & 0xF);
        let gobs_x = (w as usize * 4).div_ceil(64);
        let addr = |x: usize, y: usize| -> u64 {
            let xb = x * 4;
            ((y / (8 * bh)) * gobs_x * bh * 512 + (xb / 64) * bh * 512 + ((y % (8 * bh)) / 8) * 512
                + ((xb % 64) / 32) * 256 + ((y % 8) / 2) * 64 + ((xb % 32) / 16) * 32 + (y % 2) * 16 + (xb % 16)) as u64
        };
        // viewport 0
        let vf = |k: usize| f32::from_bits(r[0x280 + k]);
        let (sx, sy, tx, ty) = (vf(0), vf(1), vf(3), vf(4));
        let (zs, zt) = (vf(2), vf(5));
        let ztest = r[0x4B3] & 1 != 0;
        let zwrite = r[0x4BA] & 1 != 0;
        let zfunc = r[0x4C3];
        let pass = move |z: f32, old: f32| -> bool {
            match zfunc & 0xF { // GL (0x200+n) and D3D (1+n) encodings share the low bits pattern
                _ if zfunc >= 0x200 => match zfunc - 0x200 { 0 => false, 1 => z < old, 2 => z == old, 3 => z <= old, 4 => z > old, 5 => z != old, 6 => z >= old, _ => true },
                1 => false, 2 => z < old, 3 => z == old, 4 => z <= old, 5 => z > old, 6 => z != old, 7 => z >= old, _ => true,
            }
        };
        let mut zbuf = if ztest || zwrite { cb.gpu.zeta().map(|d| std::mem::take(d)) } else { None };
        for tri in &tris {
            // clip-space -> window, plus per-vertex varyings divided by w (0x1F <- 1/w)
            let mut sc = [(0f32, 0f32); 3];
            let mut zw = [0f32; 3];
            let mut vary: Vec<[f32; 0x100]> = Vec::new();
            let mut behind = false;
            for (k, o) in tri.iter().enumerate() {
                let cw = o[0x1F];
                if cw <= 0.0 { behind = true; }
                let iw = 1.0 / cw;
                sc[k] = (o[0x1C] * iw * sx + tx, o[0x1D] * iw * sy + ty);
                zw[k] = o[0x1E] * iw * zs + zt;
                let mut va = [0f32; 0x100];
                for j in 0x20..0x100 { va[j] = o[j] * iw; }
                va[0x1F] = iw;
                vary.push(va);
            }
            if behind { continue; } // no clipping yet
            let area = (sc[1].0 - sc[0].0) * (sc[2].1 - sc[0].1) - (sc[2].0 - sc[0].0) * (sc[1].1 - sc[0].1);
            if area.abs() < 1e-8 { continue; }
            if cull != 0 {
                // y grows downward in window space when the viewport flips (sy < 0)
                let ccw = (area > 0.0) == (sy < 0.0);
                let front = ccw == front_ccw;
                let culled = match cull { 0x404 => front, 0x405 => !front, 0x408 => true, _ => false };
                if culled { continue; }
            }
            let x0 = sc.iter().map(|p| p.0).fold(f32::MAX, f32::min).floor().max(0.0) as i32;
            let x1 = sc.iter().map(|p| p.0).fold(f32::MIN, f32::max).ceil().min(w as f32) as i32;
            let y0 = sc.iter().map(|p| p.1).fold(f32::MAX, f32::min).floor().max(0.0) as i32;
            let y1 = sc.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil().min(h as f32) as i32;
            let edge = |a: (f32, f32), b: (f32, f32), p: (f32, f32)| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
            let mut t = Thread::new();
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = (x as f32 + 0.5, y as f32 + 0.5);
                    let b0 = edge(sc[1], sc[2], p) / area;
                    let b1 = edge(sc[2], sc[0], p) / area;
                    let b2 = 1.0 - b0 - b1;
                    if b0 < 0.0 || b1 < 0.0 || b2 < 0.0 { continue; }
                    if let Some((zw_, zb)) = zbuf.as_mut() {
                        let z = b0 * zw[0] + b1 * zw[1] + b2 * zw[2];
                        let zi = y as usize * *zw_ + x as usize;
                        if zi < zb.len() {
                            if ztest && !pass(z, zb[zi]) { continue; }
                            if zwrite { zb[zi] = z; }
                        }
                    }
                    let ip = Interp { bary: [b0, b1, b2], vary: [&vary[0], &vary[1], &vary[2]], frag_xy: p };
                    t.r = [0; 256];
                    crate::shader::TRACE.with(|c| c.set(std::env::var("SHADER_TRACE").map(|v| v == format!("{x},{y}")).unwrap_or(false)));
                    cb.stage = 4;
                    if let Err(e) = shader::run(&fs, &mut t, Some(&ip), &mut cb) {
                        if self_report(&mut cb.gpu.shader_errors, &e) { eprintln!("[gpu] fragment shader: {e}"); }
                        return;
                    }
                    if std::mem::take(&mut t.killed) { continue; }
                    let mut src = [0, 1, 2, 3].map(|k| f32::from_bits(t.r[k]).clamp(0.0, 1.0));
                    let pa = rt_cpu + addr(x as usize, y as usize);
                    if blend {
                        let d = cb.mem.read_n(pa, 4).unwrap_or(0) as u32;
                        let dst = [0, 8, 16, 24].map(|s| ((d >> s) & 0xFF) as f32 / 255.0);
                        let fac = |f: u32, c: usize| -> f32 {
                            match f {
                                1 | 0x4000 => 0.0, 2 | 0x4001 => 1.0,
                                3 | 0x4300 => src[c], 4 | 0x4301 => 1.0 - src[c],
                                5 | 0x4302 => src[3], 6 | 0x4303 => 1.0 - src[3],
                                7 | 0x4304 => dst[3], 8 | 0x4305 => 1.0 - dst[3],
                                9 | 0x4306 => dst[c], 10 | 0x4307 => 1.0 - dst[c],
                                _ => 1.0,
                            }
                        };
                        let comb = |op: u32, s: f32, d: f32| match op {
                            2 | 0x800A => s - d, 3 | 0x800B => d - s, 4 | 0x8007 => s.min(d), 5 | 0x8008 => s.max(d), _ => s + d,
                        };
                        let mut outc = [0f32; 4];
                        for c in 0..4 {
                            let (op, sf, df) = if c < 3 { (bop, bsrc, bdst) } else { (aop, asrc, adst) };
                            outc[c] = comb(op, src[c] * fac(sf, c), dst[c] * fac(df, c)).clamp(0.0, 1.0);
                        }
                        src = outc;
                    }
                    let px = src.map(|v| (v * 255.0 + 0.5) as u8);
                    let _ = cb.mem.write(pa, &px);
                }
            }
        }
        if let Some(z) = zbuf { if let Some(d) = cb.gpu.zeta() { *d = z; } }
    }

    pub fn enable_vulkan(&mut self) -> Result<String, String> {
        let vk = crate::vk::Vk::new()?;
        let name = vk.name.clone();
        self.vk = Some(vk);
        Ok(name)
    }

    /// Byte offset of pixel (x, y) in a block-linear RGBA8 surface.
    fn bl_offset(x: usize, y: usize, w: usize, bh: usize) -> usize {
        let xb = x * 4;
        let gobs_x = (w * 4).div_ceil(64);
        (y / (8 * bh)) * gobs_x * bh * 512 + (xb / 64) * bh * 512 + ((y % (8 * bh)) / 8) * 512
            + ((xb % 64) / 32) * 256 + ((y % 8) / 2) * 64 + ((xb % 32) / 16) * 32 + (y % 2) * 16 + (xb % 16)
    }

    fn rt_info(&self) -> (u64, usize, usize, usize) {
        let r = &self.regs3d;
        (((r[0x200] as u64 & 0xFF) << 32) | r[0x201] as u64, r[0x202] as usize, r[0x203] as usize, 1usize << ((r[0x205] >> 4) & 0xF))
    }

    /// Ends the open Vulkan session and writes its results back to guest memory.
    pub fn flush(&mut self, mem: &mut Memory) {
        let Some(vk) = self.vk.as_mut() else { return };
        match vk.end() {
            Ok(Some(((rt_va, z_va, w, h), color, depth))) => {
                let (w, h) = (w as usize, h as usize);
                let bh = self.rt_bh;
                if let Some(base) = self.translate(rt_va) {
                    let size = Self::bl_offset(w - 1, h - 1, w, bh) + 4;
                    let mut raw = vec![0u8; size];
                    let _ = mem.read(base, &mut raw);
                    for y in 0..h {
                        for x in 0..w {
                            let o = Self::bl_offset(x, y, w, bh);
                            raw[o..o + 4].copy_from_slice(&color[(y * w + x) * 4..(y * w + x) * 4 + 4]);
                        }
                    }
                    let _ = mem.write(base, &raw);
                }
                if let (Some(d), true) = (depth, z_va != 0) {
                    if let Some(e) = self.depth.get_mut(&z_va) { if e.1.len() == d.len() { e.1 = d; } }
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("[vk] {e}"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_vk(&mut self, mem: &mut Memory, r: &[u32], verts: &[crate::shader::Thread], order: &[usize], topo: u32, vs_key: u64, fs_key: u64) -> Result<(), String> {
        use crate::spirv::{cbuf_binding, tex_binding, Stage, VERTEX_ID_LOCATION};
        let (vs_code, vs_if) = self.spv_cache[&vs_key].clone().map_err(|e| e.to_string())?;
        let (fs_code, fs_if) = self.spv_cache[&fs_key].clone().map_err(|e| e.to_string())?;
        // session for this render target / depth buffer
        let (rt_va, w, h, bh) = self.rt_info();
        let ztest = r[0x4B3] & 1 != 0;
        let zwrite = r[0x4BA] & 1 != 0;
        let z_va = if (ztest || zwrite) && r[0x54E] & 1 != 0 { ((r[0x3F8] as u64 & 0xFF) << 32) | r[0x3F9] as u64 } else { 0 };
        let key = (rt_va, z_va, w as u32, h as u32);
        if !self.vk.as_ref().unwrap().has_session(key) {
            self.flush(mem);
            let base = self.translate(rt_va).ok_or("render target not mapped")?;
            let size = Self::bl_offset(w - 1, h - 1, w, bh) + 4;
            let mut raw = vec![0u8; size];
            mem.read(base, &mut raw).map_err(|_| "render target read fault")?;
            let mut color = vec![0u8; w * h * 4];
            for y in 0..h { for x in 0..w { let o = Self::bl_offset(x, y, w, bh); color[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&raw[o..o + 4]); } }
            let depth = if z_va != 0 { self.zeta().map(|d| d.1.clone()) } else { None };
            if depth.as_ref().is_some_and(|d| d.len() != w * h) { return Err("depth buffer size differs from render target".into()); }
            self.rt_bh = bh;
            self.vk.as_mut().unwrap().begin(key, &color, depth.as_deref())?;
        }
        // vertex stream: 32 vec4 per vertex
        let mut vertices = Vec::with_capacity(order.len() * 128);
        for &k in order {
            let t = &verts[k];
            let mut rec = [0f32; 128];
            rec.copy_from_slice(&t.attr_in[0x20..0xA0]);
            if vs_if.inputs.contains(&VERTEX_ID_LOCATION) { rec[VERTEX_ID_LOCATION as usize * 4] = f32::from_bits(t.vertex_id); }
            vertices.extend_from_slice(&rec);
        }
        // constant buffers and textures
        let mut buffers = Vec::new();
        let mut textures = Vec::new();
        for (st, iface, sidx) in [(Stage::Vertex, &vs_if, 0usize), (Stage::Fragment, &fs_if, 4usize)] {
            for &c in &iface.cbufs {
                let (va, size) = self.cbufs[sidx][c as usize];
                let mut data = vec![0u8; (size as usize).clamp(16, 0x10000)];
                if va != 0 { if let Some(cpu) = self.translate(va) { let _ = mem.read(cpu, &mut data); } }
                buffers.push((cbuf_binding(st, c), data));
            }
            for (k, &off) in iface.textures.iter().enumerate() {
                let mut cb = CbufReader { gpu: self, mem: &mut *mem, stage: sidx };
                use crate::shader::Cbuf;
                let handle = cb.tex_handle(off);
                let tex = cb.decode_texture(handle).ok_or("texture not decodable")?;
                textures.push((tex_binding(st, k), tex));
            }
        }
        let vf = |k: usize| f32::from_bits(r[0x280 + k]);
        let (sx, sy, sz, tx, ty, tz) = (vf(0), vf(1), vf(2), vf(3), vf(4), vf(5));
        let map_cmp = |v: u32| if v >= 0x200 { (v - 0x200).min(7) } else { v.saturating_sub(1).min(7) };
        let map_factor = |v: u32| match v {
            1 | 0x4000 => 0, 2 | 0x4001 => 1, 3 | 0x4300 => 2, 4 | 0x4301 => 3, 5 | 0x4302 => 6, 6 | 0x4303 => 7,
            7 | 0x4304 => 8, 8 | 0x4305 => 9, 9 | 0x4306 => 4, 10 | 0x4307 => 5, _ => 1,
        };
        let map_op = |v: u32| match v { 2 | 0x800A => 1, 3 | 0x800B => 2, 4 | 0x8007 => 3, 5 | 0x8008 => 4, _ => 0 };
        let cull = if r[0x646] & 1 != 0 { match r[0x648] { 0x404 => 1, 0x405 => 2, 0x408 => 3, _ => 0 } } else { 0 };
        let front_ccw = r[0x647] != 0x900;
        let bf = |k: usize| r[0x780 + k];
        let state = crate::vk::State {
            topology: match topo { 0 => 0, 1 => 1, 3 => 2, 4 => 3, 5 => 4, _ => 5 },
            cull,
            front_ccw: front_ccw != (sy < 0.0),
            depth_test: ztest,
            depth_write: zwrite,
            depth_op: map_cmp(r[0x4C3]),
            blend: r[0x4D8] & 1 != 0,
            blend_f: [map_op(bf(1)), map_factor(bf(2)), map_factor(bf(3)), map_op(bf(4)), map_factor(bf(5)), map_factor(bf(6))],
            has_depth: false,
        };
        let dc = crate::vk::DrawCall {
            vs: &vs_code, vs_key, fs: &fs_code, fs_key, vs_iface: &vs_if, fs_iface: &fs_if, state,
            vertices: &vertices, vertex_count: order.len() as u32, buffers, textures,
            viewport: crate::vk::Viewport { x: tx - sx, y: ty - sy, width: 2.0 * sx, height: 2.0 * sy, minDepth: tz.clamp(0.0, 1.0), maxDepth: (tz + sz).clamp(0.0, 1.0) },
            scissor: crate::vk::Rect2D { x: 0, y: 0, width: w as u32, height: h as u32 },
        };
        self.vk.as_mut().unwrap().draw(dc)
    }

    fn dma_launch(&mut self, mem: &mut Memory, ctl: u32) {
        self.flush(mem);
        let r = &self.regs_dma;
        let src = ((r[0x100] as u64 & 0xFF) << 32) | r[0x101] as u64;
        let dst = ((r[0x102] as u64 & 0xFF) << 32) | r[0x103] as u64;
        let (pitch_in, pitch_out) = (r[0x104] as u64, r[0x105] as u64);
        let multi = ctl & (1 << 9) != 0;
        let mut len = r[0x106] as u64;
        let lines = if multi { r[0x107] as u64 } else { 1 };
        // with remap on, line length, surface widths and origin X count elements, not bytes
        let mut bpe = 1u64;
        if ctl & (1 << 10) != 0 {
            let comp = ((r[0x1C2] >> 16) & 3) as u64 + 1;
            let ncomp = ((r[0x1C2] >> 24) & 3) as u64 + 1;
            bpe = comp * ncomp;
            len *= bpe;
        }
        // block-linear surface parameters: (block size reg, width, height, origin reg)
        let bl = |blk: u32, width: u32, origin: u32| move |x: u64, y: u64| -> u64 {
            let bh = 1u64 << ((blk >> 4) & 0xF);
            let gobs_x = (width as u64 * bpe).div_ceil(64);
            let (x, y) = (x + (origin & 0xFFFF) as u64 * bpe, y + (origin >> 16) as u64);
            (y / (8 * bh)) * gobs_x * bh * 512 + (x / 64) * bh * 512 + ((y % (8 * bh)) / 8) * 512
                + ((x % 64) / 32) * 256 + ((y % 8) / 2) * 64 + ((x % 32) / 16) * 32 + (y % 2) * 16 + (x % 16)
        };
        let src_pitch = ctl & (1 << 7) != 0;
        let dst_pitch = ctl & (1 << 8) != 0;
        let src_bl = bl(r[0x1CA], r[0x1CB], r[0x1CF]);
        let dst_bl = bl(r[0x1C3], r[0x1C4], r[0x1C8]);
        let mut line = vec![0u8; len as usize];
        for y in 0..lines {
            for x in (0..len).step_by(16) {
                let n = (len - x).min(16) as usize;
                let sa = if src_pitch || !multi { src + y * pitch_in + x } else { src + src_bl(x, y) };
                let Some(c) = self.translate(sa) else { return };
                let _ = mem.read(c, &mut line[x as usize..x as usize + n]);
            }
            for x in (0..len).step_by(16) {
                let n = (len - x).min(16) as usize;
                let da = if dst_pitch || !multi { dst + y * pitch_out + x } else { dst + dst_bl(x, y) };
                let Some(c) = self.translate(da) else { return };
                let _ = mem.write(c, &line[x as usize..x as usize + n]);
            }
        }
        self.copies += 1;
    }

    fn semaphore(&mut self, mem: &mut Memory, ctl: u32) {
        self.flush(mem);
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

    fn zeta(&mut self) -> Option<&mut (usize, Vec<f32>)> {
        let r = &self.regs3d;
        if r[0x54E] & 1 == 0 { return None; }
        let va = ((r[0x3F8] as u64 & 0xFF) << 32) | r[0x3F9] as u64;
        let (w, h) = (r[0x48A] as usize, r[0x48B] as usize & 0xFFFF);
        if w == 0 || h == 0 || w * h > 1 << 24 { return None; }
        let e = self.depth.entry(va).or_insert_with(|| (w, vec![1.0; w * h]));
        if e.1.len() != w * h { *e = (w, vec![1.0; w * h]); }
        Some(e)
    }

    fn clear(&mut self, mem: &mut Memory, ctl: u32) {
        self.flush(mem);
        if ctl & 1 != 0 {
            let z = f32::from_bits(self.regs3d[0x364]);
            if let Some(d) = self.zeta() { d.1.fill(z); }
        }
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
        if std::env::var_os("GPU_SUMMARY").is_some() {
            eprintln!("[gpu] clear rt{rt} va={va:#x} {width}x{height} fmt={format:#x} tile={tile:#x} color={col:?} mapped={}", self.translate(va).is_some());
        }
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

fn self_report(seen: &mut Vec<String>, e: &str) -> bool {
    if seen.iter().any(|s| s == e) { return false; }
    seen.push(e.to_string());
    true
}

struct CbufReader<'a> {
    gpu: &'a mut Gpu,
    mem: &'a mut Memory,
    stage: usize,
}

impl CbufReader<'_> {
    fn desc(&mut self, pool_reg: usize, idx: u32) -> [u32; 8] {
        let r = &self.gpu.regs3d;
        let pool = ((r[pool_reg] as u64 & 0xFF) << 32) | r[pool_reg + 1] as u64;
        let mut w = [0u32; 8];
        if let Some(c) = self.gpu.translate(pool + idx as u64 * 32) {
            for k in 0..8 { w[k] = self.mem.read_n(c + 4 * k as u64, 4).unwrap_or(0) as u32; }
        }
        w
    }

    /// Decodes a whole texture to RGBA8 (texel centers, so bilinear sampling returns exact texels).
    fn decode_texture(&mut self, handle: u32) -> Option<crate::vk::Texture> {
        use crate::shader::Cbuf;
        let th = self.desc(0x55D, handle & 0xFFFFF);
        let sh = self.desc(0x557, handle >> 20);
        let (w, h) = ((th[4] & 0xFFFF) + 1, (th[5] & 0xFFFF) + 1);
        if w * h > 4096 * 4096 { return None; }
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let c = self.sample(handle, (x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
                rgba.extend(c.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
            }
        }
        let wrap = |m: u32| match m { 0 => 0, 1 => 1, _ => 2 };
        Some(crate::vk::Texture { width: w, height: h, rgba, linear: (sh[1] & 3) == 2, wrap: [wrap(sh[0] & 7), wrap((sh[0] >> 3) & 7)] })
    }
}

impl crate::shader::Cbuf for CbufReader<'_> {
    fn tex_handle(&mut self, off: u32) -> u32 {
        let idx = self.gpu.regs3d[0x982] & 0x1F;
        self.read(idx, off)
    }

    fn sample(&mut self, handle: u32, u: f32, v: f32) -> [f32; 4] {
        let r = &self.gpu.regs3d;
        let tic_pool = ((r[0x55D] as u64 & 0xFF) << 32) | r[0x55E] as u64;
        let tsc_pool = ((r[0x557] as u64 & 0xFF) << 32) | r[0x558] as u64;
        let (tic, tsc) = (handle & 0xFFFFF, handle >> 20);
        let rd = |gpu: &Gpu, mem: &mut Memory, va: u64| -> [u32; 8] {
            let mut w = [0u32; 8];
            if let Some(c) = gpu.translate(va) {
                for k in 0..8 { w[k] = mem.read_n(c + 4 * k as u64, 4).unwrap_or(0) as u32; }
            }
            w
        };
        let th = rd(self.gpu, self.mem, tic_pool + tic as u64 * 32);
        let sh = rd(self.gpu, self.mem, tsc_pool + tsc as u64 * 32);
        let addr = th[1] as u64 | ((th[2] as u64 & 0xFFFF) << 32);
        let version = (th[2] >> 21) & 7;
        let (w, h) = ((th[4] & 0xFFFF) as i64 + 1, (th[5] & 0xFFFF) as i64 + 1);
        let fmt = th[0] & 0x7F;
        let bpp: u64 = match fmt { 0x08 | 0x09 | 0x0D | 0x0F | 0x0C => 4, 0x1D => 1, 0x15 | 0x18 | 0x1E => 2, 0x01 => 16, 0x02 | 0x05 => 8, _ => 4 };
        let bh = 1u64 << ((th[3] >> 3) & 7);
        let pitch = ((th[3] & 0xFFFF) as u64) << 5;
        let bc = crate::bcn::block_bytes(fmt);
        let bpp = bc.unwrap_or(bpp);
        if std::env::var_os("GPU_SUMMARY").is_some() {
            thread_local!(static SEEN: std::cell::RefCell<std::collections::HashSet<[u32; 8]>> = Default::default());
            if SEEN.with(|s| s.borrow_mut().insert(th)) {
                eprintln!("[tic] {tic} va {addr:#x} {w}x{h} fmt {fmt:#x} ver {version} bh {bh} pitch {pitch} raw {th:08x?} tsc {sh:08x?}");
            }
        }
        let gobs_x = (if bc.is_some() { (w as u64).div_ceil(4) } else { w as u64 } * bpp).div_ceil(64);
        let wrap = |c: i64, n: i64, mode: u32| -> i64 {
            match mode { 0 => c.rem_euclid(n), 1 => { let m = c.rem_euclid(2 * n); if m < n { m } else { 2 * n - 1 - m } }, _ => c.clamp(0, n - 1) }
        };
        let (wu, wv) = (sh[0] & 7, (sh[0] >> 3) & 7);
        let texel = |gpu: &Gpu, mem: &mut Memory, x: i64, y: i64| -> [f32; 4] {
            let (x, y) = (wrap(x, w, wu) as u64, wrap(y, h, wv) as u64);
            let (fx, fy) = (x, y);
            let (x, y) = if bc.is_some() { (x / 4, y / 4) } else { (x, y) };
            let off = if version == 3 || version == 4 {
                let xb = x * bpp;
                (y / (8 * bh)) * gobs_x * bh * 512 + (xb / 64) * bh * 512 + ((y % (8 * bh)) / 8) * 512
                    + ((xb % 64) / 32) * 256 + ((y % 8) / 2) * 64 + ((xb % 32) / 16) * 32 + (y % 2) * 16 + (xb % 16)
            } else {
                y * pitch + x * bpp
            };
            let Some(c) = gpu.translate(addr + off) else { return [0.0; 4] };
            if bc.is_some() {
                let mut blk = [0u8; 16];
                if mem.read(c, &mut blk[..bpp as usize]).is_err() { return [0.0; 4]; }
                let px = crate::bcn::decode(fmt, &blk)[((fy % 4) * 4 + fx % 4) as usize];
                return px.map(|v| v as f32 / 255.0);
            }
            let raw = mem.read_n(c, bpp.min(8) as usize).unwrap_or(0);
            match fmt {
                0x08 | 0x09 => [0, 8, 16, 24].map(|s| ((raw >> s) & 0xFF) as f32 / 255.0),
                0x0C => { // B8G8R8A8 -> rgba
                    let c = [0, 8, 16, 24].map(|s| ((raw >> s) & 0xFF) as f32 / 255.0);
                    [c[2], c[1], c[0], c[3]]
                }
                0x1D => [(raw & 0xFF) as f32 / 255.0, 0.0, 0.0, 1.0],
                0x15 => { // B5G6R5
                    [((raw >> 11) & 31) as f32 / 31.0, ((raw >> 5) & 63) as f32 / 63.0, (raw & 31) as f32 / 31.0, 1.0]
                }
                _ => [0, 8, 16, 24].map(|s| ((raw >> s) & 0xFF) as f32 / 255.0),
            }
        };
        let linear = (sh[1] & 3) == 2;
        let mut c = if linear {
            let (fx, fy) = (u * w as f32 - 0.5, v * h as f32 - 0.5);
            let (x0, y0) = (fx.floor() as i64, fy.floor() as i64);
            let (ax, ay) = (fx - fx.floor(), fy - fy.floor());
            let (a, b, c2, d) = (texel(self.gpu, self.mem, x0, y0), texel(self.gpu, self.mem, x0 + 1, y0),
                texel(self.gpu, self.mem, x0, y0 + 1), texel(self.gpu, self.mem, x0 + 1, y0 + 1));
            [0, 1, 2, 3].map(|k| (a[k] * (1.0 - ax) + b[k] * ax) * (1.0 - ay) + (c2[k] * (1.0 - ax) + d[k] * ax) * ay)
        } else {
            texel(self.gpu, self.mem, (u * w as f32).floor() as i64, (v * h as f32).floor() as i64)
        };
        // component swizzle (x/y/z/w sources)
        let src = c;
        for k in 0..4 {
            c[k] = match (th[0] >> (19 + 3 * k)) & 7 { 0 => 0.0, 2 => src[0], 3 => src[1], 4 => src[2], 5 => src[3], 7 => 1.0, _ => src[k] };
        }
        c
    }

    fn read(&mut self, idx: u32, off: u32) -> u32 {
        let (va, size) = self.gpu.cbufs[self.stage][idx as usize % 18];
        if va == 0 || off >= size { return 0; }
        match self.gpu.translate(va + off as u64) {
            Some(cpu) => self.mem.read_n(cpu, 4).unwrap_or(0) as u32,
            None => 0,
        }
    }
}
