//! switchemu core: usable from the desktop binary and from the Android app (JNI).
pub mod cpu;
pub mod gfx;
pub mod hid;
pub mod ipc;
pub mod kernel;
pub mod mem;
pub mod nro;
pub mod services;
#[cfg(target_os = "android")]
mod android;

/// Text the guest prints (svcOutputDebugString). Desktop: stdout. Android: on-screen log.
pub fn guest_log(s: &str) {
    #[cfg(target_os = "android")]
    android::log(s);
    #[cfg(not(target_os = "android"))]
    {
        use std::io::Write;
        print!("{s}");
        let _ = std::io::stdout().flush();
    }
}

pub const IMAGE_BASE: u64 = 0x0800_0000;
pub const STACK_TOP: u64 = 0x1000_0000;
pub const STACK_SIZE: usize = 0x10_0000;
pub const CONFIG_BASE: u64 = 0x1F10_0000;
pub const STUBS: u64 = 0x1F20_0000; // +0: svc ExitProcess (main LR), +4: svc ExitThread (thread LR)
pub const HEAP_SIZE: usize = 0x400_0000; // 64 MiB handed to homebrew via OverrideHeap

// Homebrew ABI loader config entry keys.
const ENTRY_END: u32 = 0;
const ENTRY_MAIN_THREAD: u32 = 1;
const ENTRY_OVERRIDE_HEAP: u32 = 3;
const ENTRY_ARGV: u32 = 5;
const ENTRY_SYSCALL_HINT: u32 = 6;
const ENTRY_APPLET_TYPE: u32 = 7;

fn entry(key: u32, v0: u64, v1: u64) -> [u8; 24] {
    let mut e = [0u8; 24];
    e[0..4].copy_from_slice(&key.to_le_bytes());
    e[8..16].copy_from_slice(&v0.to_le_bytes());
    e[16..24].copy_from_slice(&v1.to_le_bytes());
    e
}

/// Load an NRO and set up the process exactly like hbloader does. Returns the kernel and memory ready to run.
pub fn boot(file: &[u8], name: &str) -> Result<(kernel::Kernel, mem::Memory), String> {
    let mut mem = mem::Memory::new();
    let loaded = nro::load(file, &mut mem, IMAGE_BASE)?;
    mem.map(STACK_TOP - STACK_SIZE as u64, STACK_SIZE);
    mem.map(STUBS, 0x1000);
    mem.write_n(STUBS, 4, 0xD400_00E1).unwrap(); // svc #0x7
    mem.write_n(STUBS + 4, 4, 0xD400_0141).unwrap(); // svc #0xA

    let mut k = kernel::Kernel::new(kernel::HEAP_REGION.0);
    mem.map(k.heap_base, HEAP_SIZE);

    let mut cpu = cpu::Cpu::new();
    cpu.pc = loaded.entry;
    cpu.sp = STACK_TOP;
    cpu.tpidrro = k.alloc_tls(&mut mem);
    cpu.x[1] = u64::MAX;
    cpu.x[30] = STUBS;
    let (_, main_handle) = k.add_thread(cpu, kernel::TState::Ready);

    // Loader config (what hbloader passes to every NRO).
    mem.map(CONFIG_BASE, 0x1000);
    let argv_addr = CONFIG_BASE + 0x800;
    mem.write(argv_addr, format!("sdmc:/switch/{name}\0").as_bytes()).unwrap();
    let mut cfg = Vec::new();
    cfg.extend(entry(ENTRY_MAIN_THREAD, main_handle as u64, 0));
    cfg.extend(entry(ENTRY_OVERRIDE_HEAP, k.heap_base, HEAP_SIZE as u64));
    cfg.extend(entry(ENTRY_ARGV, 0, argv_addr));
    cfg.extend(entry(ENTRY_SYSCALL_HINT, u64::MAX, u64::MAX));
    cfg.extend(entry(ENTRY_APPLET_TYPE, 0 /* Application */, 0));
    cfg.extend(entry(ENTRY_END, 0, 0));
    mem.write(CONFIG_BASE, &cfg).unwrap();
    k.threads[0].cpu.x[0] = CONFIG_BASE;
    Ok((k, mem))
}
