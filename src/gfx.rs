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

#[derive(Default)]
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
    next_fd: u32,
}

fn rd32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}

impl Gfx {
    pub fn new() -> Self {
        Gfx { frame: vec![0; SCREEN_W * SCREEN_H], next_nvmap: 1, next_fd: 1, ..Default::default() }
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
            _ => {} // generic: echo input back (already in `data`)
        }
        0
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
        let w = (s.width as usize).min(SCREEN_W);
        let h = (s.height as usize).min(SCREEN_H);
        let mut raw = vec![0u8; size.saturating_sub(s.offset) as usize];
        if mem.read(addr, &mut raw).is_err() {
            return;
        }
        let pitch = s.pitch as usize;
        let bh = 1usize << s.block_height_log2;
        let gobs_x = pitch.div_ceil(64);
        for y in 0..h {
            for x in 0..w {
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
                    self.frame[y * SCREEN_W + x] = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
                }
            }
        }
        self.frames += 1;
        self.dirty = true;
    }
}
