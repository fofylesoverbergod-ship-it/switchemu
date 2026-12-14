//! switchemu core: usable from the desktop binary and from the Android app (JNI).
pub mod cpu;
pub mod gfx;
pub mod gpu;
pub mod shader;
pub mod spirv;
pub mod vk;
pub mod hid;
pub mod ipc;
pub mod kernel;
pub mod mem;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]
pub mod nce;
pub mod nro;
pub mod nso;
pub mod crypto;
pub mod nca;
pub mod xci;
pub mod bcn;
pub mod hle;
pub mod audio;
pub mod audren;
pub mod net;
pub mod ssl;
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
pub const HEAP_SIZE: usize = 0x6000_0000; // 1.5 GiB handed to homebrew via OverrideHeap ("full memory" mode); pages are touched lazily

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

/// True when this build can run guest code natively (AArch64 Linux/Android host).
pub const NCE_AVAILABLE: bool = cfg!(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")));

/// Load an NRO and set up the process exactly like hbloader does. Returns the kernel and memory ready to run.
/// With `nce`, guest memory is mapped at identical host addresses and the code is patched for native execution.
pub fn boot(file: &[u8], name: &str, nce: bool) -> Result<(kernel::Kernel, mem::Memory), String> {
    if nce && !NCE_AVAILABLE {
        return Err("NCE needs an AArch64 Linux/Android host".into());
    }
    let mut mem = mem::Memory::new();
    mem.fixed = nce;
    // Executable: NRO (homebrew), NSO (single module) or PFS0 ExeFS / NSP-style container of NSOs.
    let mut modules: Vec<nro::Loaded> = Vec::new();
    let is_nro = file.len() > 0x14 && &file[0x10..0x14] == b"NRO0";
    if is_nro {
        modules.push(nro::load(file, &mut mem, IMAGE_BASE)?);
    } else if file.starts_with(b"NSO0") {
        modules.push(nso::load(file, &mut mem, IMAGE_BASE)?);
    } else if file.starts_with(b"PFS0") {
        let files = nso::pfs0(file)?;
        let mut base = IMAGE_BASE;
        for want in ["rtld", "main", "subsdk0", "subsdk1", "subsdk2", "subsdk3", "subsdk4", "subsdk5", "subsdk6", "subsdk7", "subsdk8", "subsdk9", "sdk"] {
            if let Some((_, data)) = files.iter().find(|(n, _)| n == want) {
                let l = nso::load(data, &mut mem, base)?;
                eprintln!("[load] {want} at {base:#x}..{:#x}", l.image_end);
                base = (l.image_end + 0x100_0000) & !0xFFFFF; // room for NCE trampolines
                modules.push(l);
            }
        }
        if modules.is_empty() {
            let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
            return Err(format!("PFS0 has no NSO modules (files: {names:?}); encrypted NCA-based NSPs need keys and are not supported yet"));
        }
    } else {
        return Err("unknown executable format (expected NRO, NSO or PFS0/ExeFS)".into());
    }
    let loaded = nro::Loaded { entry: modules[0].entry, image_end: modules.last().unwrap().image_end, text: modules[0].text };
    mem.map(STACK_TOP - STACK_SIZE as u64, STACK_SIZE);
    mem.map(STUBS, 0x1000);
    mem.write_n(STUBS, 4, 0xD400_00E1).unwrap(); // svc #0x7
    mem.write_n(STUBS + 4, 4, 0xD400_0141).unwrap(); // svc #0xA

    let mut k = kernel::Kernel::new(kernel::HEAP_REGION.0);
    if is_nro {
        mem.map(k.heap_base, HEAP_SIZE); // NROs get an override heap; NSOs grow theirs with svcSetHeapSize
    }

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
    // trailing "<host>_NXLINK_" makes nxlinkStdio() connect; we turn that stream into the emulator log
    mem.write(argv_addr, format!("sdmc:/switch/{name} 0100007f_NXLINK_\0").as_bytes()).unwrap();
    let mut cfg = Vec::new();
    cfg.extend(entry(ENTRY_MAIN_THREAD, main_handle as u64, 0));
    cfg.extend(entry(ENTRY_OVERRIDE_HEAP, k.heap_base, HEAP_SIZE as u64));
    cfg.extend(entry(ENTRY_ARGV, 0, argv_addr));
    cfg.extend(entry(ENTRY_SYSCALL_HINT, u64::MAX, u64::MAX));
    cfg.extend(entry(ENTRY_APPLET_TYPE, 0 /* Application */, 0));
    cfg.extend(entry(ENTRY_END, 0, 0));
    mem.write(CONFIG_BASE, &cfg).unwrap();
    if is_nro {
        k.threads[0].cpu.x[0] = CONFIG_BASE;
    } else {
        k.threads[0].cpu.x[0] = 0;
        k.threads[0].cpu.x[1] = main_handle as u64;
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]
    if nce {
        let mut n = 0;
        for m in &modules {
            let sites = nce::count_sites(&mut mem, m.text.0, m.text.1);
            let tramp_len = ((sites + 4) * nce::TRAMP_SLOT + 0xFFF) & !0xFFF;
            let tramp = (m.image_end + 0xFFFF) & !0xFFFF; // 64 KiB aligned for 16 KiB host pages
            mem.map(tramp, tramp_len as usize);
            n += nce::patch(&mut mem, m.text.0, m.text.1, tramp, tramp_len)?;
        }
        nce::patch(&mut mem, STUBS, STUBS + 8, STUBS + 0x100, 0xF00)?;
        k.nce = true;
        eprintln!("[nce] patched {n} sites in {:#x}..{:#x}", loaded.text.0, loaded.text.1);
    }
    Ok((k, mem))
}
