use switchemu::{gfx, hid, kernel, mem};
#[cfg(windows)]
mod win;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: switchemu <file.nro> [--ipc] [--trace] [--sdmc DIR] [--headless] [--frames N] [--dump out.ppm] [--press BTN:FROM:TO]... [--nce] [--romfs romfs.bin] [--vulkan]");
        std::process::exit(2);
    }
    let trace = args.iter().any(|a| a == "--trace");
    let (file, romfs) = switchemu::nca::load_game(std::path::Path::new(&args[1])).unwrap_or_else(|e| {
        eprintln!("cannot load {}: {e}", args[1]);
        std::process::exit(1)
    });

    let name = std::path::Path::new(&args[1]).file_name().unwrap().to_string_lossy().into_owned();
    let nce = args.iter().any(|a| a == "--nce");
    let (mut k, mut mem) = switchemu::boot(&file, &name, nce).unwrap_or_else(|e| {
        eprintln!("load error: {e}");
        std::process::exit(1)
    });
    k.ipc_log = args.iter().any(|a| a == "--ipc");
    k.gfx.gpu.log = args.iter().any(|a| a == "--gpu");
    if args.iter().any(|a| a == "--vulkan") {
        match k.gfx.gpu.enable_vulkan() {
            Ok(name) => eprintln!("[vk] using Vulkan device: {name}"),
            Err(e) => eprintln!("[vk] Vulkan unavailable ({e}), using the software renderer"),
        }
    }

    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    k.romfs = romfs;
    let game_path = std::path::PathBuf::from(&args[1]);
    k.path_alias = Some((std::path::PathBuf::from("switch").join(&name), std::fs::canonicalize(&game_path).unwrap_or(game_path)));
    let wav = opt("--wav");
    if wav.is_some() { k.audio.capture = Some(Vec::new()); }
    if let Some(p) = opt("--romfs") {
        let f = std::fs::File::open(&p).unwrap_or_else(|e| { eprintln!("--romfs {p}: {e}"); std::process::exit(1) });
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        k.romfs = Some(Box::new(switchemu::nca::FileStorage(f, len)));
    }
    if let Some(d) = opt("--sdmc") {
        k.sdmc_root = d.into();
    }
    let _ = std::fs::create_dir_all(&k.sdmc_root);
    let headless = args.iter().any(|a| a == "--headless");
    let max_frames: Option<u64> = opt("--frames").and_then(|v| v.parse().ok());
    let dump = opt("--dump");
    let live_dump = dump.clone();
    let mut live_frames = 0u64;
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
        // headless: keep the dump current so a killed run still leaves its last frame
        if headless && k.gfx.frames != live_frames {
            live_frames = k.gfx.frames;
            if let Some(path) = &live_dump {
                let mut ppm = format!("P6\n{} {}\n255\n", gfx::SCREEN_W, gfx::SCREEN_H).into_bytes();
                for px in &k.gfx.frame { ppm.extend([(px >> 16) as u8, (px >> 8) as u8, *px as u8]); }
                let _ = std::fs::write(path, ppm);
                eprintln!("[emu] guest frame {live_frames} at vsync {vsyncs}");
            }
        }
        // keep going until the guest has shown at least one frame (slow software rendering in real-time NCE mode)
        max_frames.map_or(true, |m| vsyncs < m || (k.gfx.frames == 0 && vsyncs < m + 6000))
    };

    let t0 = std::time::Instant::now();
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]
    let result = if nce { k.run_nce(&mut mem, &mut hook) } else { k.run(&mut mem, trace, &mut hook) };
    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android"))))]
    let result = k.run(&mut mem, trace, &mut hook);
    if k.nce {
        eprintln!("[emu] native execution: {} SVCs", k.svc_calls);
    }
    let secs = t0.elapsed().as_secs_f64();
    eprintln!("[emu] {} instructions in {:.2}s = {:.1} MIPS", k.instructions, secs, k.instructions as f64 / secs / 1e6);
    eprintln!("[emu] frames presented by guest: {}", k.gfx.frames);
    if k.gfx.gpu.methods > 0 {
        eprintln!("[emu] gpu: {} methods, {} clears, {} draws", k.gfx.gpu.methods, k.gfx.gpu.clears, k.gfx.gpu.draws);
        if let Some(vk) = &k.gfx.gpu.vk { eprintln!("[emu] vulkan draws: {}", vk.draws); }
    }
    if let Some(path) = dump {
        let mut ppm = format!("P6\n{} {}\n255\n", gfx::SCREEN_W, gfx::SCREEN_H).into_bytes();
        for px in &k.gfx.frame {
            ppm.extend([(px >> 16) as u8, (px >> 8) as u8, *px as u8]);
        }
        std::fs::write(&path, ppm).expect("write dump");
        eprintln!("[emu] last frame written to {path}");
    }
    if let (Some(path), Some(c)) = (&wav, &k.audio.capture) {
        switchemu::audio::write_wav(path, c).expect("write wav");
        eprintln!("[emu] audio: {} frames written to {path}", c.len() / 2);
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
