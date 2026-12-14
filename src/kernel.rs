// HLE Horizon kernel: handle table, threads + cooperative scheduler, sync primitives, SVC dispatch.
use crate::cpu::{Cpu, Step};
use crate::ipc;
use crate::mem::Memory;
use std::collections::HashMap;

pub const TICK_HZ: u64 = 19_200_000;
const SLICE: u32 = 20_000; // instructions per time slice
/// Guest CPU modeled at ~1 GHz: one 19.2 MHz system tick per 52 instructions.
const INSTR_PER_TICK: u32 = 52;

pub const OK: u64 = 0;
pub const ERR_TIMEOUT: u64 = 0xEA01;
pub const ERR_INVALID_HANDLE: u64 = 0xE401;
pub const ERR_NOT_IMPL: u64 = 0xF601;
pub const ERR_NOT_FOUND: u64 = 0xF201;

pub const CUR_PROCESS: u32 = 0xFFFF_8001;
pub const CUR_THREAD: u32 = 0xFFFF_8000;

// Address-space layout reported to the guest (39-bit space).
pub const ASLR_BASE: u64 = 0x0800_0000;
pub const ASLR_SIZE: u64 = 0x7F_F800_0000;
pub const HEAP_REGION: (u64, u64) = (0x2000_0000, 0x2000_0000);
pub const ALIAS_REGION: (u64, u64) = (0x10_0000_0000, 0x10_0000_0000);
pub const STACK_REGION: (u64, u64) = (0x20_0000_0000, 0x1_0000_0000);
const TLS_AREA: u64 = 0x1F00_0000;
pub const THREAD_EXIT_STUB: u64 = 0x1F20_0004; // `svc #0xA`

pub enum Obj {
    Thread(usize),
    Session(u32), // service object id
    Event(bool),
    /// 0 = hid, 1 = time
    SharedMem(u8),
    TransferMem,
}

pub struct ServiceObj {
    pub kind: String,
    pub domain: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum TState {
    Created,
    Ready,
    Exited,
    Sleeping(u64),
    WaitSync { handles: Vec<u32>, deadline: Option<u64> },
    WaitCond { key: u64, mutex: u64, tag: u32, deadline: Option<u64> },
    Reacquire { mutex: u64, tag: u32 },
}

pub struct Thread {
    pub cpu: Cpu,
    pub state: TState,
    pub handle: u32,
}

pub struct Kernel {
    pub threads: Vec<Thread>,
    pub cur: usize,
    pub handles: HashMap<u32, Obj>,
    next_handle: u32,
    pub objects: Vec<ServiceObj>,
    pub heap_base: u64,
    pub heap_size: usize,
    pub ticks: u64,
    pub title_id: u64,
    pub ipc_log: bool,
    next_tls: u64,
    pub gfx: crate::gfx::Gfx,
    pub hid_shmem: Option<u64>,
    pub buttons: u64,
    pub sampling: u64,
    pub sdmc_root: std::path::PathBuf,
    /// The running title's RomFS (fsOpenDataStorageByCurrentProcess).
    pub romfs: Option<Box<dyn crate::nca::Storage>>,
    /// applet storages (launch parameters, CreateStorage)
    pub am_storages: Vec<Vec<u8>>,
    pub audio: crate::audio::Audio,
    pub net: crate::net::Net,
    pub ssl: crate::ssl::Ssl,
    /// guest (fp, lr) at the current SVC, for debug backtraces
    pub svc_frame: (u64, u64),
    pub trace_range: Option<(u64, u64)>,
    /// (guest path on the SD card, host file): the running NRO, so romfsInit can open itself
    pub path_alias: Option<(std::path::PathBuf, std::path::PathBuf)>,
    pub dir_pos: HashMap<u32, usize>,
    pub vsync_event: u32,
    next_vsync: u64,
    sub_tick: u32,
    pub instructions: u64,
    pub nce: bool,
    pub svc_calls: u64,
}

/// Called by the run loop between time slices; returns false to stop emulation.
pub type FrameHook<'a> = dyn FnMut(&mut Kernel, &mut Memory) -> bool + 'a;

enum After {
    Continue,
    Yield,
    Exit(i32),
}

fn ns_to_ticks(ns: u64) -> u64 {
    ((ns as u128) * TICK_HZ as u128 / 1_000_000_000) as u64
}

fn deadline(now: u64, ns: u64) -> Option<u64> {
    if ns as i64 == -1 || ns == u64::MAX { None } else { Some(now + ns_to_ticks(ns).max(1)) }
}

impl Kernel {
    /// Host folder backing the title's save data (next to the emulated SD card).
    pub fn save_root(&self) -> std::path::PathBuf {
        self.sdmc_root.with_file_name("save").join(format!("{:016x}", self.title_id))
    }

    pub fn new(heap_base: u64) -> Self {
        Kernel {
            threads: Vec::new(),
            cur: 0,
            handles: HashMap::new(),
            next_handle: 0x10001,
            objects: Vec::new(),
            heap_base,
            heap_size: 0,
            ticks: 0,
            title_id: 0x0100_0000_0000_1000,
            ipc_log: false,
            next_tls: TLS_AREA,
            gfx: crate::gfx::Gfx::new(),
            hid_shmem: None,
            buttons: 0,
            sampling: 0,
            sdmc_root: std::path::PathBuf::from("sdmc"),
            romfs: None,
            am_storages: Vec::new(),
            audio: Default::default(),
            net: Default::default(),
            ssl: Default::default(),
            svc_frame: (0, 0),
            trace_range: std::env::var("TRACE_RANGE").ok().and_then(|v| { let (a, b) = v.split_once('-')?; Some((u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(b, 16).ok()?)) }),
            path_alias: None,
            dir_pos: HashMap::new(),
            vsync_event: 0,
            next_vsync: 0,
            sub_tick: 0,
            instructions: 0,
            nce: false,
            svc_calls: 0,
        }
    }

    pub fn new_handle(&mut self, o: Obj) -> u32 {
        let h = self.next_handle;
        self.next_handle += 1;
        self.handles.insert(h, o);
        h
    }

    pub fn new_object(&mut self, kind: &str) -> u32 {
        self.objects.push(ServiceObj { kind: kind.to_string(), domain: false });
        (self.objects.len() - 1) as u32
    }

    pub fn new_session(&mut self, kind: &str) -> u32 {
        let id = self.new_object(kind);
        self.new_handle(Obj::Session(id))
    }

    pub fn alloc_tls(&mut self, mem: &mut Memory) -> u64 {
        let t = self.next_tls;
        self.next_tls += 0x10000; // 64 KiB apart: safe for 16 KiB host pages in NCE mode
        mem.map(t, 0x1000);
        t
    }

    pub fn add_thread(&mut self, cpu: Cpu, state: TState) -> (usize, u32) {
        let idx = self.threads.len();
        self.threads.push(Thread { cpu, state, handle: 0 });
        let h = self.new_handle(Obj::Thread(idx));
        self.threads[idx].handle = h;
        (idx, h)
    }

    fn resolve(&self, h: u32) -> u32 {
        if h == CUR_THREAD { self.threads[self.cur].handle } else { h }
    }

    fn signaled(&self, h: u32) -> bool {
        match self.handles.get(&self.resolve(h)) {
            Some(Obj::Thread(i)) => self.threads[*i].state == TState::Exited,
            Some(Obj::Event(s)) => *s,
            Some(Obj::Session(_)) => false,
            _ => true,
        }
    }

    // Wake threads whose conditions are met; pick the next runnable thread. Returns false on deadlock/all exited.
    fn schedule(&mut self, mem: &mut Memory) -> bool {
        loop {
            for idx in 0..self.threads.len() {
                let st = self.threads[idx].state.clone();
                match st {
                    TState::Sleeping(t) if self.ticks >= t => self.threads[idx].state = TState::Ready,
                    TState::WaitSync { handles, deadline } => {
                        if let Some(i) = handles.iter().position(|&h| self.signaled(h)) {
                            let c = &mut self.threads[idx].cpu;
                            c.x[0] = OK;
                            c.x[1] = i as u64;
                            self.threads[idx].state = TState::Ready;
                        } else if deadline.map_or(false, |d| self.ticks >= d) {
                            self.threads[idx].cpu.x[0] = ERR_TIMEOUT;
                            self.threads[idx].state = TState::Ready;
                        }
                    }
                    TState::WaitCond { mutex, tag, deadline: Some(d), .. } if self.ticks >= d => {
                        self.threads[idx].cpu.x[0] = ERR_TIMEOUT;
                        self.threads[idx].state = TState::Reacquire { mutex, tag };
                    }
                    TState::Reacquire { mutex, tag } => {
                        if mem.read_n(mutex, 4).map(|v| v == 0).unwrap_or(true) {
                            let _ = mem.write_n(mutex, 4, tag as u64);
                            self.threads[idx].state = TState::Ready;
                        }
                    }
                    _ => {}
                }
            }
            let n = self.threads.len();
            for off in 1..=n {
                let idx = (self.cur + off) % n;
                if self.threads[idx].state == TState::Ready {
                    if idx != self.cur { self.threads[idx].cpu.excl = None; }
                    self.cur = idx;
                    return true;
                }
            }
            // Nothing runnable: fast-forward time to the earliest deadline.
            let next = self
                .threads
                .iter()
                .filter_map(|t| match &t.state {
                    TState::Sleeping(d) => Some(*d),
                    TState::WaitSync { deadline: Some(d), .. } => Some(*d),
                    TState::WaitCond { deadline: Some(d), .. } => Some(*d),
                    _ => None,
                })
                .min();
            let waiting_on_events = self.threads.iter().any(|t| matches!(t.state, TState::WaitSync { .. }));
            match next {
                Some(d) if d > self.ticks => self.ticks = d.min(self.next_vsync.max(self.ticks + 1)),
                _ if waiting_on_events && self.next_vsync > self.ticks => self.ticks = self.next_vsync,
                _ => return false,
            }
            if self.ticks >= self.next_vsync {
                return false; // let run() deliver vsync, then reschedule
            }
        }
    }

    pub fn run(&mut self, mem: &mut Memory, trace: bool, hook: &mut FrameHook) -> Result<i32, String> {
        if self.vsync_event == 0 {
            self.vsync_event = self.new_handle(Obj::Event(false));
        }
        loop {
            if self.ticks >= self.next_vsync {
                self.next_vsync = self.ticks + TICK_HZ / 60;
                if let Some(Obj::Event(s)) = self.handles.get_mut(&self.vsync_event) {
                    *s = true;
                }
                if let Some(shm) = self.hid_shmem {
                    self.sampling += 1;
                    crate::hid::write_npad(mem, shm, self.sampling, self.buttons);
                }
                for e in self.audio.tick(mem) {
                    if let Some(Obj::Event(s)) = self.handles.get_mut(&e) { *s = true; }
                }
                if !hook(self, mem) {
                    return Ok(0);
                }
            }
            if !self.schedule(mem) {
                if self.ticks >= self.next_vsync {
                    continue;
                }
                let states: Vec<String> = self.threads.iter().map(|t| format!("{:?}@{:#x}", t.state, t.cpu.pc)).collect();
                if self.threads.iter().all(|t| t.state == TState::Exited) {
                    return Ok(0);
                }
                return Err(format!("deadlock: no runnable threads: {states:?}"));
            }
            let cur = self.cur;
            self.threads[cur].cpu.cntpct = self.ticks;
            for _ in 0..SLICE {
                if trace {
                    let pc = self.threads[cur].cpu.pc;
                    if self.trace_range.map_or(true, |(lo, hi)| pc >= lo && pc < hi) {
                        let c = &self.threads[cur].cpu;
                        eprintln!("[t{cur}] {:#x} x0={:x} x1={:x}", pc, c.x[0], c.x[1]);
                    }
                }
                self.instructions += 1;
                self.sub_tick += 1;
                if self.sub_tick >= INSTR_PER_TICK {
                    self.sub_tick = 0;
                    self.ticks += 1;
                    self.threads[cur].cpu.cntpct = self.ticks;
                }
                let step = self.threads[cur].cpu.step(mem).map_err(|e| {
                    format!("{e}\n[emu] thread {cur} regs: {:x?} sp={:#x}", self.threads[cur].cpu.x, self.threads[cur].cpu.sp)
                })?;
                if let Step::Svc(id) = step {
                    let mut cpu = std::mem::replace(&mut self.threads[cur].cpu, Cpu::new());
                    let r = self.svc(id, &mut cpu, mem);
                    self.threads[cur].cpu = cpu;
                    match r? {
                        After::Continue => {}
                        After::Yield => break,
                        After::Exit(c) => return Ok(c),
                    }
                    if self.threads[cur].state != TState::Ready {
                        break;
                    }
                }
            }
        }
    }

    /// Native execution loop: each thread runs on the host CPU until its next SVC.
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]
    pub fn run_nce(&mut self, mem: &mut Memory, hook: &mut FrameHook) -> Result<i32, String> {
        use crate::nce;
        if self.vsync_event == 0 {
            self.vsync_event = self.new_handle(Obj::Event(false));
        }
        let mul = nce::tick_mul(nce::counter_freq());
        let start = nce::scale(nce::counter(), mul);
        let mut skew = 0u64; // virtual time skipped while all threads were blocked
        let mut ctx = nce::Ctx::new();
        ctx.cnt_mul = mul;
        loop {
            let real = nce::scale(nce::counter(), mul) - start;
            self.ticks = self.ticks.max(real + skew);
            // Guest reads of the counter see the same clock as the kernel.
            ctx.cnt_off = (self.ticks).wrapping_sub(nce::scale(nce::counter(), mul));
            if self.ticks >= self.next_vsync {
                self.next_vsync = self.ticks + TICK_HZ / 60;
                if let Some(Obj::Event(s)) = self.handles.get_mut(&self.vsync_event) {
                    *s = true;
                }
                if let Some(shm) = self.hid_shmem {
                    self.sampling += 1;
                    crate::hid::write_npad(mem, shm, self.sampling, self.buttons);
                }
                for e in self.audio.tick(mem) {
                    if let Some(Obj::Event(s)) = self.handles.get_mut(&e) { *s = true; }
                }
                if !hook(self, mem) {
                    return Ok(0);
                }
            }
            let before = self.ticks;
            let ok = self.schedule(mem);
            skew += self.ticks - before;
            if !ok {
                if self.ticks >= self.next_vsync {
                    continue;
                }
                if self.threads.iter().all(|t| t.state == TState::Exited) {
                    return Ok(0);
                }
                let states: Vec<String> = self.threads.iter().map(|t| format!("{:?}@{:#x}", t.state, t.cpu.pc)).collect();
                return Err(format!("deadlock: no runnable threads: {states:?}"));
            }
            let cur = self.cur;
            self.threads[cur].cpu.cntpct = self.ticks;
            ctx.cnt_off = self.ticks.wrapping_sub(nce::scale(nce::counter(), mul));
            let id = nce::run(&mut ctx, &mut self.threads[cur].cpu);
            let now = nce::scale(nce::counter(), mul).wrapping_add(ctx.cnt_off);
            self.ticks = self.ticks.max(now);
            skew = self.ticks.saturating_sub(nce::scale(nce::counter(), mul) - start);
            self.svc_calls += 1;
            let mut cpu = std::mem::replace(&mut self.threads[cur].cpu, Cpu::new());
            let r = self.svc(id, &mut cpu, mem);
            self.threads[cur].cpu = cpu;
            if let After::Exit(c) = r? {
                return Ok(c);
            }
        }
    }

    fn svc(&mut self, id: u16, cpu: &mut Cpu, mem: &mut Memory) -> Result<After, String> {
        self.svc_frame = (cpu.x[29], cpu.x[30]);
        let x = cpu.x;
        let cur = self.cur;
        match id {
            0x01 => {
                let size = x[1] as usize;
                if size > self.heap_size {
                    mem.map(self.heap_base + self.heap_size as u64, size - self.heap_size);
                    self.heap_size = size;
                }
                cpu.x[0] = OK;
                cpu.x[1] = self.heap_base;
            }
            0x02 | 0x03 => cpu.x[0] = OK,
            0x04 => {
                // MapMemory(dst, src, size): move the bytes (src becomes inaccessible on real HW).
                let mut buf = vec![0u8; x[2] as usize];
                mem.read(x[1], &mut buf).map_err(|f| format!("MapMemory src fault {:#x}", f.0))?;
                mem.map(x[0], buf.len());
                mem.write(x[0], &buf).unwrap();
                cpu.x[0] = OK;
            }
            0x05 => {
                // UnmapMemory(dst, src, size): copy back
                if let Some(buf) = mem.unmap(x[0]) {
                    let _ = mem.write(x[1], &buf[..(x[2] as usize).min(buf.len())]);
                }
                cpu.x[0] = OK;
            }
            0x06 => {
                let (base, size, ty, perm) = query(mem, x[2]);
                let mut info = [0u8; 0x28];
                info[0..8].copy_from_slice(&base.to_le_bytes());
                info[8..16].copy_from_slice(&size.to_le_bytes());
                info[16..20].copy_from_slice(&ty.to_le_bytes());
                info[24..28].copy_from_slice(&perm.to_le_bytes());
                mem.write(x[0], &info).map_err(|f| format!("QueryMemory bad out ptr {:#x}", f.0))?;
                cpu.x[0] = OK;
                cpu.x[1] = 0;
            }
            0x07 => return Ok(After::Exit(0)),
            0x08 => {
                // CreateThread(out, entry, arg, stack_top, prio, core)
                let mut c = Cpu::new();
                c.pc = x[1];
                c.x[0] = x[2];
                c.sp = x[3] & !0xF;
                c.x[30] = THREAD_EXIT_STUB;
                c.tpidrro = self.alloc_tls(mem);
                let (_, h) = self.add_thread(c, TState::Created);
                cpu.x[0] = OK;
                cpu.x[1] = h as u64;
            }
            0x09 => {
                cpu.x[0] = match self.handles.get(&(x[0] as u32)) {
                    Some(Obj::Thread(i)) => {
                        self.threads[*i].state = TState::Ready;
                        OK
                    }
                    _ => ERR_INVALID_HANDLE,
                };
            }
            0x0A => {
                self.threads[cur].state = TState::Exited;
                return Ok(After::Yield);
            }
            0x0B => {
                cpu.x[0] = OK;
                let ns = x[0] as i64;
                if ns > 0 {
                    self.threads[cur].state = TState::Sleeping(self.ticks + ns_to_ticks(ns as u64).max(1));
                }
                return Ok(After::Yield);
            }
            0x0C => { cpu.x[0] = OK; cpu.x[1] = 44; }
            0x0D | 0x0F => cpu.x[0] = OK,
            0x0E => { cpu.x[0] = OK; cpu.x[1] = 0; cpu.x[2] = 0xF; }
            0x10 => cpu.x[0] = 0,
            0x11 | 0x12 | 0x17 => {
                // SignalEvent / ClearEvent / ResetSignal
                let sig = id == 0x11;
                cpu.x[0] = match self.handles.get_mut(&(x[0] as u32)) {
                    Some(Obj::Event(s)) => { *s = sig; OK }
                    Some(_) => OK,
                    None => ERR_INVALID_HANDLE,
                };
            }
            0x13 => {
                // MapSharedMemory(handle, addr, size, perm) - only hid hands out shared memory so far
                if !mem.is_mapped(x[1]) {
                    mem.map(x[1], x[2] as usize);
                }
                match self.handles.get(&(x[0] as u32)) {
                    Some(Obj::SharedMem(0)) => {
                        self.hid_shmem = Some(x[1]);
                        crate::hid::write_npad(mem, x[1], self.sampling, self.buttons);
                    }
                    Some(Obj::SharedMem(1)) => crate::hle::write_time_shmem(self, mem, x[1]),
                    _ => {}
                }
                cpu.x[0] = OK;
            }
            0x14 => { mem.unmap(x[1]); cpu.x[0] = OK; }
            0x15 => {
                let h = self.new_handle(Obj::TransferMem);
                cpu.x[0] = OK;
                cpu.x[1] = h as u64;
            }
            0x16 => {
                let h = x[0] as u32;
                if !matches!(self.handles.get(&h), Some(Obj::Thread(_))) {
                    self.handles.remove(&h);
                }
                cpu.x[0] = OK;
            }
            0x18 => {
                // WaitSynchronization(out_idx, handles*, count, timeout)
                let n = x[2] as usize;
                let mut hs = Vec::with_capacity(n);
                for k in 0..n {
                    hs.push(mem.read_n(x[1] + 4 * k as u64, 4).map_err(|f| format!("WaitSync bad ptr {:#x}", f.0))? as u32);
                }
                if let Some(i) = hs.iter().position(|&h| self.signaled(h)) {
                    cpu.x[0] = OK;
                    cpu.x[1] = i as u64;
                } else if x[3] == 0 {
                    cpu.x[0] = ERR_TIMEOUT;
                } else {
                    self.threads[cur].state = TState::WaitSync { handles: hs, deadline: deadline(self.ticks, x[3]) };
                    return Ok(After::Yield);
                }
            }
            0x19 => cpu.x[0] = OK,
            0x1A => {
                // ArbitrateLock: owner will release via ArbitrateUnlock; libnx re-checks ownership, so yield.
                cpu.x[0] = OK;
                return Ok(After::Yield);
            }
            0x1B => {
                mem.write_n(x[0], 4, 0).map_err(|f| format!("ArbitrateUnlock fault {:#x}", f.0))?;
                cpu.x[0] = OK;
            }
            0x1C => {
                // WaitProcessWideKeyAtomic(mutex, key, tag, timeout)
                mem.write_n(x[0], 4, 0).map_err(|f| format!("cond mutex fault {:#x}", f.0))?;
                let _ = mem.write_n(x[1], 4, 1);
                cpu.x[0] = OK;
                let st = if x[3] == 0 {
                    cpu.x[0] = ERR_TIMEOUT;
                    TState::Reacquire { mutex: x[0], tag: x[2] as u32 }
                } else {
                    TState::WaitCond { key: x[1], mutex: x[0], tag: x[2] as u32, deadline: deadline(self.ticks, x[3]) }
                };
                self.threads[cur].state = st;
                return Ok(After::Yield);
            }
            0x1D => {
                // SignalProcessWideKey(key, count)
                let mut left = x[1] as i32;
                for t in self.threads.iter_mut() {
                    if left == 0 { break; }
                    if let TState::WaitCond { key, mutex, tag, .. } = t.state.clone() {
                        if key == x[0] {
                            t.cpu.x[0] = OK;
                            t.state = TState::Reacquire { mutex, tag };
                            left -= 1;
                        }
                    }
                }
                if !self.threads.iter().any(|t| matches!(t.state, TState::WaitCond { key, .. } if key == x[0])) {
                    let _ = mem.write_n(x[0], 4, 0);
                }
                cpu.x[0] = OK;
            }
            0x1E => cpu.x[0] = self.ticks,
            0x1F => {
                let name = read_cstr(mem, x[1]);
                if name == "sm:" {
                    let h = self.new_session("sm:");
                    cpu.x[0] = OK;
                    cpu.x[1] = h as u64;
                } else {
                    eprintln!("[svc] ConnectToNamedPort(\"{name}\"): unknown port");
                    cpu.x[0] = ERR_NOT_FOUND;
                }
            }
            0x21 => {
                let tls = cpu.tpidrro;
                cpu.x[0] = ipc::handle(self, mem, tls, x[0] as u32)?;
                if std::mem::take(&mut self.gfx.present_wait) {
                    // Like the real display queue: a queued frame holds the producer until the next vsync.
                    self.threads[cur].state = TState::Sleeping(self.next_vsync);
                    return Ok(After::Yield);
                }
            }
            0x24 => { cpu.x[0] = OK; cpu.x[1] = 0x51; }
            0x25 => {
                let h = self.resolve(x[1] as u32);
                cpu.x[0] = OK;
                cpu.x[1] = match self.handles.get(&h) { Some(Obj::Thread(i)) => *i as u64 + 1, _ => 1 };
            }
            0x26 => {
                eprintln!("[svc] Break: reason={:#x} info={:#x} size={:#x} (guest abort)", x[0], x[1], x[2]);
                if x[2] >= 4 {
                    if let Ok(v) = mem.read_n(x[1], 4) {
                        eprintln!("[svc] Break info word: {:#x} (result module {} desc {})", v, v & 0x1FF, (v >> 9) & 0x1FFF);
                    }
                }
                return Ok(After::Exit(1));
            }
            0x27 => {
                let mut buf = vec![0u8; x[1] as usize];
                mem.read(x[0], &mut buf).map_err(|f| format!("OutputDebugString bad ptr {:#x}", f.0))?;
                crate::guest_log(&String::from_utf8_lossy(&buf));
                cpu.x[0] = OK;
            }
            0x29 => {
                let (id0, id1) = (x[1] as u32, x[3]);
                let v = match id0 {
                    0 => Some(0xF),
                    1 => Some(u64::MAX),
                    2 => Some(ALIAS_REGION.0),
                    3 => Some(ALIAS_REGION.1),
                    4 => Some(HEAP_REGION.0),
                    5 => Some(HEAP_REGION.1),
                    6 | 21 => Some(0x1000_0000), // 256 MiB for the application (libnx NSOs size their heap from this)
                    7 | 22 => Some(self.heap_size as u64 + 0x100_0000),
                    8 | 9 | 10 | 16 | 17 | 20 => Some(0),
                    11 => Some(0x1234_5678_9ABC_DEF0u64.wrapping_mul(id1 + 1) ^ self.ticks),
                    12 => Some(ASLR_BASE),
                    13 => Some(ASLR_SIZE),
                    14 => Some(STACK_REGION.0),
                    15 => Some(STACK_REGION.1),
                    18 => Some(self.title_id),
                    23 => Some(1),
                    _ => None,
                };
                match v {
                    Some(v) => { cpu.x[0] = OK; cpu.x[1] = v; }
                    None => cpu.x[0] = ERR_NOT_IMPL,
                }
            }
            0x45 => {
                // CreateEvent -> (writable, readable) share state; approximate with one event each
                let w = self.new_handle(Obj::Event(false));
                let r = self.new_handle(Obj::Event(false));
                cpu.x[0] = OK;
                cpu.x[1] = w as u64;
                cpu.x[2] = r as u64;
            }
            _ => {
                eprintln!("[svc] unimplemented svc {:#x} at pc {:#x}", id, cpu.pc - 4);
                cpu.x[0] = ERR_NOT_IMPL;
            }
        }
        Ok(After::Continue)
    }
}

fn read_cstr(mem: &mut Memory, ptr: u64) -> String {
    let mut s = Vec::new();
    for k in 0..64 {
        match mem.read_n(ptr + k, 1) {
            Ok(0) | Err(_) => break,
            Ok(b) => s.push(b as u8),
        }
    }
    String::from_utf8_lossy(&s).into_owned()
}

fn query(mem: &Memory, addr: u64) -> (u64, u64, u32, u32) {
    let mut regs: Vec<(u64, u64)> = mem.regions.iter().map(|r| (r.base, r.data.len() as u64)).collect();
    regs.sort();
    for &(b, s) in &regs {
        if addr >= b && addr < b + s {
            return (b, s, 3, 3);
        }
    }
    let mut lo = 0u64;
    let mut hi = 1u64 << 39;
    for &(b, s) in &regs {
        if b + s <= addr && b + s > lo { lo = b + s; }
        if b > addr && b < hi { hi = b; }
    }
    (lo, hi - lo, 0, 0)
}
