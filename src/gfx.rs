// Display stack HLE: nvmap memory objects, IGraphicBufferProducer (binder parcels), framebuffer readback.
use crate::mem::Memory;
use std::collections::HashMap;

pub const SCREEN_W: usize = 1280;
pub const SCREEN_H: usize = 720;
pub const BINDER_ID: u32 = 1;

#[derive(Clone, Debug)]
pub struct Surface {
    pub nvmap_id: u32,
    pub width: u32,
    pub height: u32,
    pub layout: u32, // 1 pitch, 3 block-linear
    pub pitch: u32,
    pub offset: u32,
    pub block_height_log2: u32,
    pub format: u32,
}

pub struct Gfx {
    pub nvmap: HashMap<u32, (u64, u32)>, // handle/id -> (addr, size)
    next_nvmap: u32,
    pub slots: HashMap<i32, Surface>,
    next_slot: i32,
    pub frame: Vec<u32>, // 0RGB, SCREEN_W x SCREEN_H
    pub frames: u64,
    pub dirty: bool,
    pub present_wait: bool,
    pub nv_fds: HashMap<u32, String>,
    pub gpu: crate::gpu::Gpu,
    next_fd: u32,
}

/// Syncpoint used for all GPU channel fences (work completes synchronously at submit).
const GPU_SYNCPT: u32 = 18;

fn rd64(b: &[u8], o: usize) -> u64 {
    rd32(b, o) as u64 | (rd32(b, o + 4) as u64) << 32
}

fn rd32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}

impl Gfx {
    pub fn new() -> Self {
        Gfx {
            nvmap: HashMap::new(),
            next_nvmap: 1,
            slots: HashMap::new(),
            next_slot: 0,
            frame: vec![0; SCREEN_W * SCREEN_H],
            frames: 0,
            dirty: false,
            present_wait: false,
            nv_fds: HashMap::new(),
            next_fd: 1,
            gpu: crate::gpu::Gpu::new(),
        }
    }

    pub fn nv_open(&mut self, path: &str) -> u32 {
        let fd = self.next_fd;
        self.next_fd += 1;
        self.nv_fds.insert(fd, path.to_string());
        fd
    }

    // Returns nv error code; `data` is in/out ioctl buffer.
    pub fn nv_ioctl(&mut self, fd: u32, cmd: u32, data: &mut Vec<u8>) -> u32 {
        let dev = self.nv_fds.get(&fd).cloned().unwrap_or_default();
        let put = |d: &mut Vec<u8>, o: usize, v: u32| {
            if d.len() < o + 4 { d.resize(o + 4, 0); }
            d[o..o + 4].copy_from_slice(&v.to_le_bytes());
        };
        match (dev.as_str(), cmd & 0xFFFF) {
            ("/dev/nvmap", 0x0101) => {
                // CREATE {size, handle}
                let h = self.next_nvmap;
                self.next_nvmap += 1;
                self.nvmap.insert(h, (0, rd32(data, 0)));
                put(data, 4, h);
            }
            ("/dev/nvmap", 0x0103) => {
                // FROM_ID {id, handle}
                let id = rd32(data, 0);
                put(data, 4, id);
            }
            ("/dev/nvmap", 0x0104) => {
                // ALLOC {handle, heapmask, flags, align, kind, pad[7], addr}
                let h = rd32(data, 0);
                let addr = u64::from_le_bytes(data[0x18..0x20].try_into().unwrap_or([0; 8]));
                if let Some(e) = self.nvmap.get_mut(&h) { e.0 = addr; }
            }
            ("/dev/nvmap", 0x010E) => {
                // GET_ID {id, handle}
                let h = rd32(data, 4);
                put(data, 0, h);
            }
            ("/dev/nvmap", 0x0109) => {
                // PARAM {handle, param, result}
                let h = rd32(data, 0);
                let size = self.nvmap.get(&h).map(|e| e.1).unwrap_or(0);
                put(data, 8, if rd32(data, 4) == 1 { size } else { 0 });
            }
            ("/dev/nvhost-as-gpu", 0x4102) => {
                // ALLOC_SPACE {pages, page_size, flags, pad, offset}
                let (pages, page_size, flags) = (rd32(data, 0) as u64, rd32(data, 4) as u64, rd32(data, 8));
                if flags & 1 == 0 {
                    let va = self.gpu.alloc_va(pages * page_size, page_size);
                    put(data, 0x10, va as u32);
                    put(data, 0x14, (va >> 32) as u32);
                }
            }
            ("/dev/nvhost-as-gpu", 0x4106) => {
                // MAP_BUFFER_EX {flags, kind, nvmap_handle, page_size, buffer_offset, mapping_size, offset}
                let flags = rd32(data, 0);
                let h = rd32(data, 8);
                let buf_off = rd64(data, 0x10);
                let (addr, nsize) = self.nvmap.get(&h).copied().unwrap_or((0, 0));
                let mut size = rd64(data, 0x18);
                if size == 0 { size = nsize as u64 - buf_off.min(nsize as u64); }
                let va = if flags & 1 != 0 { rd64(data, 0x20) } else { self.gpu.alloc_va(size, rd32(data, 0xC) as u64) };
                if addr != 0 {
                    self.gpu.map(va, size, addr + buf_off);
                }
                put(data, 0x20, va as u32);
                put(data, 0x24, (va >> 32) as u32);
            }
            ("/dev/nvhost-as-gpu", 0x4105) => {
                // UNMAP_BUFFER {offset}
                self.gpu.unmap(rd64(data, 0));
            }
            ("/dev/nvhost-ctrl-gpu", 0x4705) => {
                // GET_CHARACTERISTICS: the Tegra X1's GM20B
                let words: [u32; 40] = [
                    0x120, 0xB, 0xA1, 1, 0x40000, 0, 0, 0, 2, 0x20, 0x20000, 0x20000, 27, 0x30000, 1, 0x503, 0x503, 0x80, 40, 0,
                    0x55, 0, 0x902D, 0xB197, 0xB1C0, 0xB06F, 0xA140, 0xB0B5, 1, 0, 2, 1, 0, 1, 0x21D70, 0, 0x3032_6D67, 0x62, 0, 0,
                ];
                if data.len() < 0xB0 { data.resize(0xB0, 0); }
                data[0..8].copy_from_slice(&0xA0u64.to_le_bytes());
                for (k, w) in words.iter().enumerate() { put(data, 0x10 + 4 * k, *w); }
            }
            ("/dev/nvhost-ctrl-gpu", 0x4706) => put(data, 0x10, 0x3), // GET_TPC_MASKS
            ("/dev/nvhost-ctrl-gpu", 0x4701) => put(data, 0, 0x1A00), // ZCULL_GET_CTX_SIZE
            ("/dev/nvhost-ctrl-gpu", 0x4702) => {
                for (k, w) in [0x20u32, 0x20, 0x400, 0x800, 0x20, 0x20, 0xC0, 0x20, 0x40, 0x10].iter().enumerate() { put(data, 4 * k, *w); }
            }
            ("/dev/nvhost-ctrl-gpu", 0x4714) => { // GET_GPU_TIME
                if data.len() < 0x10 { data.resize(0x10, 0); }
                let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
                data[0..8].copy_from_slice(&t.to_le_bytes());
            }
            ("/dev/nvhost-gpu", 0x481A) => {
                // ALLOC_GPFIFO_EX2 -> fence {id, value} at 0xC
                put(data, 0xC, GPU_SYNCPT);
                put(data, 0x10, self.gpu.syncpts[GPU_SYNCPT as usize]);
            }
            _ => {} // generic: echo input back (already in `data`)
        }
        0
    }

    /// Ioctl2: an ioctl with an extra input buffer (used for GPFIFO submission).
    pub fn nv_ioctl2(&mut self, mem: &mut Memory, fd: u32, cmd: u32, data: &mut Vec<u8>, extra: &[u8]) -> u32 {
        let dev = self.nv_fds.get(&fd).cloned().unwrap_or_default();
        if dev == "/dev/nvhost-gpu" && matches!(cmd & 0xFF, 0x08 | 0x1B) {
            // SUBMIT_GPFIFO {gpfifo, num_entries, flags, fence{id, value}} + entries in `extra`
            let n = rd32(data, 8) as usize;
            let entries: Vec<u64> = extra.chunks(8).take(n).map(|c| {
                let mut b = [0u8; 8];
                b[..c.len()].copy_from_slice(c);
                u64::from_le_bytes(b)
            }).collect();
            self.gpu.submit(mem, &entries);
            let sp = &mut self.gpu.syncpts[GPU_SYNCPT as usize];
            *sp = sp.wrapping_add(2);
            let v = *sp;
            if data.len() < 0x18 { data.resize(0x18, 0); }
            data[0x10..0x14].copy_from_slice(&GPU_SYNCPT.to_le_bytes());
            data[0x14..0x18].copy_from_slice(&v.to_le_bytes());
            return 0;
        }
        self.nv_ioctl(fd, cmd, data)
    }

    // Handle an IGraphicBufferProducer transaction. Returns reply parcel bytes.
    pub fn transact(&mut self, mem: &mut Memory, code: u32, parcel: &[u8]) -> Vec<u8> {
        let payload_size = rd32(parcel, 0) as usize;
        let payload_off = rd32(parcel, 4) as usize;
        let p = parcel.get(payload_off..payload_off + payload_size).unwrap_or(&[]);
        // Skip interface token: strict-mode u32, then String16 (len, utf16 chars incl. NUL, 4-aligned).
        let slen = rd32(p, 4) as usize;
        let args = 8 + (((slen + 1) * 2 + 3) & !3);
        let mut out: Vec<u32> = Vec::new();
        let qbo = |o: &mut Vec<u32>| o.extend([SCREEN_W as u32, SCREEN_H as u32, 0, 0]);
        match code {
            3 => {
                // DEQUEUE_BUFFER -> slot, fence present, flattened NvMultiFence (len 0x24, 0 fds, num_fences 0), status
                let n = self.slots.len().max(1) as i32;
                let slot = self.next_slot % n;
                self.next_slot = (slot + 1) % n;
                out.extend([slot as u32, 1, 0x24, 0]);
                out.extend([0u32; 9]);
                out.push(0);
            }
            7 => {
                // QUEUE_BUFFER(slot, input) -> QueueBufferOutput, status
                let slot = rd32(p, args) as i32;
                self.present(mem, slot);
                self.present_wait = true;
                qbo(&mut out);
                out.push(0);
            }
            10 => {
                qbo(&mut out);
                out.push(0);
            }
            14 => {
                // SET_PREALLOCATED_BUFFER(slot, present, flattened NvGraphicBuffer)
                let slot = rd32(p, args) as i32;
                if let Some(m) = (0..p.len().saturating_sub(4)).step_by(4).find(|&o| rd32(p, o) == 0xDAFF_CAFF) {
                    let pl = m + 0x28;
                    let s = Surface {
                        nvmap_id: rd32(p, m - 8),
                        format: rd32(p, m + 0x10),
                        width: rd32(p, pl),
                        height: rd32(p, pl + 4),
                        layout: rd32(p, pl + 0x10),
                        pitch: rd32(p, pl + 0x14),
                        offset: rd32(p, pl + 0x1C),
                        block_height_log2: rd32(p, pl + 0x24),
                    };
                    self.slots.insert(slot, s);
                }
                out.push(0);
            }
            1 => out.extend([0, 0]), // REQUEST_BUFFER: no buffer, status
            9 => out.extend([match rd32(p, args) { 0 => SCREEN_W as u32, 1 => SCREEN_H as u32, _ => 0 }, 0]),
            _ => out.push(0), // CANCEL, DISCONNECT, SET_BUFFER_COUNT, ...: status OK
        }
        let payload: Vec<u8> = out.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut r = Vec::new();
        for w in [payload.len() as u32, 0x10, 0, 0x10 + payload.len() as u32] {
            r.extend(w.to_le_bytes());
        }
        r.extend(payload);
        r
    }

    fn present(&mut self, mem: &mut Memory, slot: i32) {
        let Some(s) = self.slots.get(&slot).cloned() else { return };
        let Some(&(base, size)) = self.nvmap.get(&s.nvmap_id) else { return };
        let addr = base + s.offset as u64;
        let bpp = 4usize;
        let w = s.width as usize;
        let h = s.height as usize;
        if w == 0 || h == 0 { return; }
        let mut raw = vec![0u8; size.saturating_sub(s.offset) as usize];
        if mem.read(addr, &mut raw).is_err() {
            return;
        }
        if std::env::var_os("GPU_SUMMARY").is_some() {
            let nz = raw.iter().filter(|&&b| b != 0).count();
            eprintln!("[present] slot {slot} nvmap {} cpu {addr:#x} {}x{} pitch {} layout {} bh {} fmt {:#x} nonzero {nz}/{}",
                s.nvmap_id, s.width, s.height, s.pitch, s.layout, s.block_height_log2, s.format, raw.len());
        }
        let pitch = s.pitch as usize;
        let bh = 1usize << s.block_height_log2;
        let gobs_x = pitch.div_ceil(64);
        // the compositor scales the layer to the whole screen (nearest neighbour)
        for oy in 0..SCREEN_H {
            let y = oy * h / SCREEN_H;
            for ox in 0..SCREEN_W {
                let x = ox * w / SCREEN_W;
                let xb = x * bpp;
                let off = if s.layout == 3 {
                    let block_row = y / (8 * bh);
                    let gob_y = (y % (8 * bh)) / 8;
                    block_row * gobs_x * bh * 512
                        + (xb / 64) * bh * 512
                        + gob_y * 512
                        + ((xb % 64) / 32) * 256
                        + ((y % 8) / 2) * 64
                        + ((xb % 32) / 16) * 32
                        + (y % 2) * 16
                        + (xb % 16)
                } else {
                    y * pitch + xb
                };
                if off + 4 <= raw.len() {
                    let (r, g, b) = (raw[off], raw[off + 1], raw[off + 2]);
                    self.frame[oy * SCREEN_W + ox] = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
                }
            }
        }
        self.frames += 1;
        self.dirty = true;
    }
}
