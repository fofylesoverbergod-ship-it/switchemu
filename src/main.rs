mod cpu;
mod gfx;
mod hid;
mod ipc;
mod kernel;
mod mem;
mod nro;
mod services;
#[cfg(windows)]
mod win;

const IMAGE_BASE: u64 = 0x0800_0000;
const STACK_TOP: u64 = 0x1000_0000;
const STACK_SIZE: usize = 0x10_0000;
const CONFIG_BASE: u64 = 0x1F10_0000;
const STUBS: u64 = 0x1F20_0000; // +0: svc ExitProcess (main LR), +4: svc ExitThread (thread LR)
const HEAP_SIZE: usize = 0x400_0000; // 64 MiB handed to homebrew via OverrideHeap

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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: switchemu <file.nro> [--ipc] [--trace] [--sdmc DIR] [--headless] [--frames N] [--dump out.ppm] [--press BTN:FROM:TO]...");
        std::process::exit(2);
    }
    let trace = args.iter().any(|a| a == "--trace");
    let file = std::fs::read(&args[1]).unwrap_or_else(|e| {
        eprintln!("cannot read {}: {e}", args[1]);
        std::process::exit(1)
    });

    let mut mem = mem::Memory::new();
    let loaded = nro::load(&file, &mut mem, IMAGE_BASE).unwrap_or_else(|e| {
        eprintln!("load error: {e}");
        std::process::exit(1)
    });
    let _ = loaded.image_end;
    mem.map(STACK_TOP - STACK_SIZE as u64, STACK_SIZE);
    mem.map(STUBS, 0x1000);
    mem.write_n(STUBS, 4, 0xD400_00E1).unwrap(); // svc #0x7
    mem.write_n(STUBS + 4, 4, 0xD400_0141).unwrap(); // svc #0xA

    let mut k = kernel::Kernel::new(kernel::HEAP_REGION.0);
    k.ipc_log = args.iter().any(|a| a == "--ipc");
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
    let name = std::path::Path::new(&args[1]).file_name().unwrap().to_string_lossy().into_owned();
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

    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    if let Some(d) = opt("--sdmc") {
        k.sdmc_root = d.into();
    }
    let _ = std::fs::create_dir_all(&k.sdmc_root);
    let headless = args.iter().any(|a| a == "--headless");
    let max_frames: Option<u64> = opt("--frames").and_then(|v| v.parse().ok());
    let dump = opt("--dump");
    // Scripted input: --press A:60:90 holds A during vsync frames 60..90
    let presses: Vec<(u64, u64, u64)> = args
        .windows(2)
        .filter(|w| w[0] == "--press")
        .filter_map(|w| {
            let p: Vec<&str> = w[1].split(':').collect();
            Some((button_by_name(p.first()?)?, p.get(1)?.parse().ok()?, p.get(2)?.parse().ok()?))
        })
        .collect();

    #[cfg(not(windows))]
    let mut window: Option<NoWindow> = {
        if !headless { eprintln!("[emu] no window backend on this OS yet, running headless"); }
        None
    };
    #[cfg(windows)]
    let mut window = if headless {
        None
    } else {
        Some(win::Window::new("switchemu", gfx::SCREEN_W, gfx::SCREEN_H).unwrap_or_else(|| {
            eprintln!("cannot create window");
            std::process::exit(1)
        }))
    };
    let mut vsyncs: u64 = 0;
    let mut last_draw = std::time::Instant::now();
    let mut hook = |k: &mut kernel::Kernel, _mem: &mut mem::Memory| -> bool {
        vsyncs += 1;
        let mut b = 0;
        for &(btn, from, to) in &presses {
            if vsyncs >= from && vsyncs < to {
                b |= btn;
            }
        }
        #[cfg(windows)]
        if let Some(w) = window.as_mut() {
            if !w.pump() || w.key(win::vk::ESC) {
                return false;
            }
            use win::vk;
            for (key, btn) in [
                ('X' as i32, hid::btn::A), ('Z' as i32, hid::btn::B), ('S' as i32, hid::btn::X), ('A' as i32, hid::btn::Y),
                ('Q' as i32, hid::btn::L), ('W' as i32, hid::btn::R), ('1' as i32, hid::btn::ZL), ('2' as i32, hid::btn::ZR),
                (vk::ENTER, hid::btn::PLUS), (vk::BACK, hid::btn::MINUS),
                (vk::LEFT, hid::btn::LEFT), (vk::UP, hid::btn::UP), (vk::RIGHT, hid::btn::RIGHT), (vk::DOWN, hid::btn::DOWN),
            ] {
                if w.key(key) {
                    b |= btn;
                }
            }
            // Pace to ~60 Hz wall clock and redraw.
            let el = last_draw.elapsed();
            if el < std::time::Duration::from_micros(16_600) {
                std::thread::sleep(std::time::Duration::from_micros(16_600) - el);
            }
            last_draw = std::time::Instant::now();
            if k.gfx.dirty {
                k.gfx.dirty = false;
                w.draw(&k.gfx.frame);
            }
        }
        k.buttons = b;
        max_frames.map_or(true, |m| vsyncs < m)
    };

    let t0 = std::time::Instant::now();
    let result = k.run(&mut mem, trace, &mut hook);
    let secs = t0.elapsed().as_secs_f64();
    eprintln!("[emu] {} instructions in {:.2}s = {:.1} MIPS", k.instructions, secs, k.instructions as f64 / secs / 1e6);
    eprintln!("[emu] frames presented by guest: {}", k.gfx.frames);
    if let Some(path) = dump {
        let mut ppm = format!("P6\n{} {}\n255\n", gfx::SCREEN_W, gfx::SCREEN_H).into_bytes();
        for px in &k.gfx.frame {
            ppm.extend([(px >> 16) as u8, (px >> 8) as u8, *px as u8]);
        }
        std::fs::write(&path, ppm).expect("write dump");
        eprintln!("[emu] last frame written to {path}");
    }
    match result {
        Ok(code) => {
            eprintln!("[emu] process exited (code {code}) at tick {}", k.ticks);
            std::process::exit(code);
        }
        Err(e) => {
            eprintln!("[emu] error: {e}");
            std::process::exit(1);
        }
    }
}

fn button_by_name(n: &str) -> Option<u64> {
    use hid::btn::*;
    Some(match n {
        "A" => A, "B" => B, "X" => X, "Y" => Y, "L" => L, "R" => R, "ZL" => ZL, "ZR" => ZR,
        "PLUS" => PLUS, "MINUS" => MINUS, "LEFT" => LEFT, "UP" => UP, "RIGHT" => RIGHT, "DOWN" => DOWN,
        _ => return None,
    })
}

#[cfg(not(windows))]
struct NoWindow;
