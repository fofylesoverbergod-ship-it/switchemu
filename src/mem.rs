// Guest memory: a list of mapped regions. Normally plain heap buffers; in NCE mode each region is
// mmap'ed RWX at the identical host virtual address so guest code can run natively.
use std::ops::{Deref, DerefMut};

pub enum Backing {
    Heap(Vec<u8>),
    /// Windows: address space reserved up front, committed in 64 KiB chunks on first touch
    /// (big homebrew heaps would otherwise exceed the commit limit).
    #[cfg(windows)]
    Lazy { ptr: *mut u8, len: usize, committed: Vec<u64> },
    #[cfg(any(target_os = "linux", target_os = "android"))]
    Fixed(*mut u8, usize),
}

impl Deref for Backing {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Backing::Heap(v) => v,
            #[cfg(windows)]
            Backing::Lazy { ptr, len, .. } => unsafe { std::slice::from_raw_parts(*ptr, *len) },
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Backing::Fixed(p, n) => unsafe { std::slice::from_raw_parts(*p, *n) },
        }
    }
}

impl DerefMut for Backing {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Backing::Heap(v) => v,
            #[cfg(windows)]
            Backing::Lazy { ptr, len, .. } => unsafe { std::slice::from_raw_parts_mut(*ptr, *len) },
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Backing::Fixed(p, n) => unsafe { std::slice::from_raw_parts_mut(*p, *n) },
        }
    }
}

#[cfg(windows)]
unsafe extern "system" {
    fn VirtualAlloc(addr: *mut u8, size: usize, ty: u32, protect: u32) -> *mut u8;
    fn VirtualFree(addr: *mut u8, size: usize, ty: u32) -> i32;
}
#[cfg(windows)]
const CHUNK: usize = 1 << 16;

impl Backing {
    #[cfg(windows)]
    fn lazy(len: usize) -> Backing {
        let ptr = unsafe { VirtualAlloc(std::ptr::null_mut(), len, 0x2000 /* MEM_RESERVE */, 0x01 /* PAGE_NOACCESS */) };
        if ptr.is_null() { panic!("cannot reserve {len:#x} bytes of address space"); }
        Backing::Lazy { ptr, len, committed: vec![0; len.div_ceil(CHUNK).div_ceil(64)] }
    }

    /// Makes [off, off+len) accessible.
    #[inline(always)]
    fn ensure(&mut self, off: usize, len: usize) {
        #[cfg(windows)]
        if let Backing::Lazy { ptr, len: total, committed } = self {
            let (a, b) = (off / CHUNK, (off + len.max(1) - 1).min(*total - 1) / CHUNK);
            for c in a..=b {
                if committed[c / 64] >> (c % 64) & 1 == 0 {
                    let size = CHUNK.min(*total - c * CHUNK);
                    let p = unsafe { VirtualAlloc(ptr.add(c * CHUNK), size, 0x1000 /* MEM_COMMIT */, 0x04 /* PAGE_READWRITE */) };
                    if p.is_null() { panic!("out of memory committing guest heap page at +{:#x}", c * CHUNK); }
                    committed[c / 64] |= 1 << (c % 64);
                }
            }
        }
        let _ = (off, len);
    }
}

impl Drop for Backing {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Backing::Lazy { ptr, .. } = *self {
            unsafe { VirtualFree(ptr, 0, 0x8000 /* MEM_RELEASE */) };
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Backing::Fixed(p, n) = *self {
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as usize;
            unsafe { libc::munmap(p as *mut libc::c_void, (n + page - 1) & !(page - 1)) };
        }
    }
}

pub struct Region {
    pub base: u64,
    pub data: Backing,
}

const DCACHE: usize = 1 << 12;

pub struct Memory {
    pub regions: Vec<Region>,
    last: [usize; 4], // recently used data regions, most recent first
    code: usize,      // region of the last instruction fetch
    pub fixed: bool,
    pub last_pc: u64,  // map regions at identical host addresses (NCE)
    dcache: Vec<(u64, u32, u8)>, // direct-mapped decode cache: (pc, insn, class)
}

#[derive(Debug)]
pub struct Fault(pub u64);

impl Memory {
    pub fn new() -> Self {
        Memory { regions: Vec::new(), last: [0; 4], code: 0, fixed: false, last_pc: 0, dcache: vec![(u64::MAX, 0, 0); DCACHE] }
    }

    #[inline(always)]
    pub fn dcache_get(&mut self, pc: u64) -> Option<(u32, u8)> {
        self.last_pc = pc;
        let e = self.dcache[((pc >> 2) as usize) & (DCACHE - 1)];
        if e.0 == pc { Some((e.1, e.2)) } else { None }
    }

    #[inline(always)]
    pub fn dcache_put(&mut self, pc: u64, insn: u32, class: u8) {
        self.dcache[((pc >> 2) as usize) & (DCACHE - 1)] = (pc, insn, class);
    }

    /// Drop cached decodes (call when code memory may have changed).
    pub fn dcache_flush(&mut self) {
        self.dcache.iter_mut().for_each(|e| e.0 = u64::MAX);
    }

    pub fn map(&mut self, base: u64, size: usize) {
        #[cfg(windows)]
        let data = if size >= 0x1000_0000 { Backing::lazy(size) } else { Backing::Heap(vec![0; size]) };
        #[cfg(not(windows))]
        let data = if self.fixed { Self::map_fixed(base, size) } else { Backing::Heap(vec![0; size]) };
        self.regions.push(Region { base, data });
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn map_fixed(base: u64, size: usize) -> Backing {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as usize;
        let len = (size + page - 1) & !(page - 1);
        let p = unsafe {
            libc::mmap(base as *mut libc::c_void, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
        };
        if p as u64 != base {
            if p != libc::MAP_FAILED {
                unsafe { libc::munmap(p, len) };
            }
            panic!("NCE: cannot map guest memory at {base:#x} (+{size:#x}); address in use or not aligned to the {page}-byte host page");
        }
        Backing::Fixed(p as *mut u8, size)
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    #[allow(dead_code)]
    fn map_fixed(_base: u64, size: usize) -> Backing {
        Backing::Heap(vec![0; size])
    }

    // Remove the region starting exactly at `base`; returns its bytes.
    pub fn unmap(&mut self, base: u64) -> Option<Vec<u8>> {
        let idx = self.regions.iter().position(|r| r.base == base)?;
        self.last = [0; 4];
        self.code = 0;
        self.dcache_flush();
        let mut r = self.regions.remove(idx);
        let n = r.data.len();
        r.data.ensure(0, n);
        Some(r.data.to_vec())
    }

    pub fn is_mapped(&self, addr: u64) -> bool {
        self.regions.iter().any(|r| addr >= r.base && addr < r.base + r.data.len() as u64)
    }

    #[inline(always)]
    fn hit(r: &Region, addr: u64, len: usize) -> bool {
        addr.wrapping_sub(r.base) < r.data.len() as u64 && addr + len as u64 <= r.base + r.data.len() as u64
    }

    #[inline]
    fn find(&mut self, addr: u64, len: usize) -> Result<(&mut [u8], usize), Fault> {
        for k in 0..4 {
            let i = self.last[k];
            if let Some(r) = self.regions.get(i) {
                if Self::hit(r, addr, len) {
                    if k != 0 {
                        self.last.copy_within(0..k, 1);
                        self.last[0] = i;
                    }
                    let off = (addr - r.base) as usize;
                    let d = &mut self.regions[i].data;
                    d.ensure(off, len);
                    return Ok((d, off));
                }
            }
        }
        for (i, r) in self.regions.iter().enumerate() {
            if Self::hit(r, addr, len) {
                self.last.copy_within(0..3, 1);
                self.last[0] = i;
                let off = (addr - r.base) as usize;
                let d = &mut self.regions[i].data;
                d.ensure(off, len);
                return Ok((d, off));
            }
        }
        Err(Fault(addr))
    }

    /// Instruction fetch with its own region cache (code rarely leaves the image).
    #[inline]
    /// WATCH=<hex addr>: log every guest write overlapping that 8-byte word, with the last fetched pc.
    #[inline(always)]
    fn watch(&self, addr: u64, len: usize, v: u64) {
        let w = watch_addr();
        if w != 0 && addr < w + 8 && addr + len as u64 > w {
            eprintln!("[watch] write {addr:#x} len {len} value {v:#x} pc {:#x}", self.last_pc);
        }
    }

    pub fn fetch(&mut self, addr: u64) -> Result<u32, Fault> {
        self.last_pc = addr;
        let code = self.code;
        if let Some(r) = self.regions.get_mut(code) {
            if Self::hit(r, addr, 4) {
                let o = (addr - r.base) as usize;
                r.data.ensure(o, 4);
                return Ok(u32::from_le_bytes(r.data[o..o + 4].try_into().unwrap()));
            }
        }
        for (i, r) in self.regions.iter_mut().enumerate() {
            if Self::hit(r, addr, 4) {
                self.code = i;
                let o = (addr - r.base) as usize;
                r.data.ensure(o, 4);
                return Ok(u32::from_le_bytes(r.data[o..o + 4].try_into().unwrap()));
            }
        }
        Err(Fault(addr))
    }

    pub fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), Fault> {
        let (d, o) = self.find(addr, buf.len())?;
        buf.copy_from_slice(&d[o..o + buf.len()]);
        Ok(())
    }

    pub fn write(&mut self, addr: u64, buf: &[u8]) -> Result<(), Fault> {
        self.watch(addr, buf.len(), buf.get(..8.min(buf.len())).map(|b| { let mut v = [0u8; 8]; v[..b.len()].copy_from_slice(b); u64::from_le_bytes(v) }).unwrap_or(0));
        let (d, o) = self.find(addr, buf.len())?;
        d[o..o + buf.len()].copy_from_slice(buf);
        Ok(())
    }

    #[inline]
    pub fn read_n(&mut self, addr: u64, size: usize) -> Result<u64, Fault> {
        let (d, o) = self.find(addr, size)?;
        Ok(match size {
            1 => d[o] as u64,
            2 => u16::from_le_bytes([d[o], d[o + 1]]) as u64,
            4 => u32::from_le_bytes(d[o..o + 4].try_into().unwrap()) as u64,
            8 => u64::from_le_bytes(d[o..o + 8].try_into().unwrap()),
            _ => {
                let mut b = [0u8; 8];
                b[..size].copy_from_slice(&d[o..o + size]);
                u64::from_le_bytes(b)
            }
        })
    }

    #[inline]
    pub fn write_n(&mut self, addr: u64, size: usize, v: u64) -> Result<(), Fault> {
        self.watch(addr, size, v);
        let (d, o) = self.find(addr, size)?;
        d[o..o + size].copy_from_slice(&v.to_le_bytes()[..size]);
        Ok(())
    }
}

fn watch_addr() -> u64 {
    use std::sync::OnceLock;
    static W: OnceLock<u64> = OnceLock::new();
    *W.get_or_init(|| std::env::var("WATCH").ok().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0))
}
