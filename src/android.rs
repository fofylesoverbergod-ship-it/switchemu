// JNI bridge for the Android app (package dev.switchemu, class Native).
use jni::objects::{JClass, JIntArray, JString};
use jni::sys::{jboolean, jlong};
use jni::JNIEnv;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static BUTTONS: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static FRAME: Mutex<(Vec<i32>, i64)> = Mutex::new((Vec::new(), 0)); // ARGB pixels, frame number
static LOG: Mutex<String> = Mutex::new(String::new());

pub fn log(s: &str) {
    let mut l = LOG.lock().unwrap();
    l.push_str(s);
    if l.len() > 16384 {
        let cut = l.len() - 8192;
        let cut = (cut..l.len()).find(|&i| l.is_char_boundary(i)).unwrap_or(0);
        l.drain(..cut);
    }
}

fn run(path: String, sdmc: String, nce: bool) {
    // keys (prod.keys / title.keys) are looked up in the emulated SD card folder too
    if std::env::var_os("SWITCHEMU_KEYS").is_none() { unsafe { std::env::set_var("SWITCHEMU_KEYS", &sdmc) }; }
    let (data, romfs) = match crate::nca::load_game(std::path::Path::new(&path)) {
        Ok(d) => d,
        Err(e) => return log(&format!("[emu] cannot load {path}: {e}\n")),
    };
    let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (mut k, mut mem) = match crate::boot(&data, &name, nce) {
        Ok(v) => v,
        Err(e) => return log(&format!("[emu] load error: {e}\n")),
    };
    k.romfs = romfs;
    let game_path = std::path::PathBuf::from(&path);
    k.path_alias = Some((std::path::PathBuf::from("switch").join(&name), std::fs::canonicalize(&game_path).unwrap_or(game_path)));
    k.sdmc_root = sdmc.into();
    let _ = std::fs::create_dir_all(&k.sdmc_root);
    log(&format!("[emu] started {name} ({})\n", if nce { "native NCE" } else { "interpreter" }));
    match k.gfx.gpu.enable_vulkan() {
        Ok(dev) => log(&format!("[emu] GPU: Vulkan on {dev}\n")),
        Err(e) => log(&format!("[emu] GPU: software renderer ({e})\n")),
    }
    static AUDIO: std::sync::Once = std::sync::Once::new();
    AUDIO.call_once(|| match crate::audio::start_android_output() {
        Ok(()) => log("[emu] audio: AAudio 48 kHz stereo\n"),
        Err(e) => log(&format!("[emu] audio off: {e}\n")),
    });
    crate::audio::SINK.lock().unwrap().clear();
    let mut last = Instant::now();
    let mut hook = |k: &mut crate::kernel::Kernel, _m: &mut crate::mem::Memory| -> bool {
        k.buttons = BUTTONS.load(Ordering::Relaxed);
        if k.gfx.dirty {
            k.gfx.dirty = false;
            let mut f = FRAME.lock().unwrap();
            f.0.clear();
            f.0.extend(k.gfx.frame.iter().map(|&p| (p | 0xFF00_0000) as i32));
            f.1 += 1;
        }
        let el = last.elapsed();
        if el < Duration::from_micros(16_600) {
            std::thread::sleep(Duration::from_micros(16_600) - el);
        }
        last = Instant::now();
        !STOP.load(Ordering::Relaxed)
    };
    let t0 = Instant::now();
    let result = if nce { k.run_nce(&mut mem, &mut hook) } else { k.run(&mut mem, false, &mut hook) };
    match result {
        Ok(code) => log(&format!("[emu] exited with code {code}\n")),
        Err(e) => log(&format!("[emu] error: {e}\n")),
    }
    let secs = t0.elapsed().as_secs_f64();
    if nce {
        log(&format!("[emu] {} SVCs in {:.1}s\n", k.svc_calls, secs));
    } else {
        log(&format!("[emu] {:.1} MIPS\n", k.instructions as f64 / secs / 1e6));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_switchemu_Native_start(mut env: JNIEnv, _c: JClass, path: JString, sdmc: JString, nce: jboolean) -> jboolean {
    let path: String = match env.get_string(&path) { Ok(s) => s.into(), Err(_) => return 0 };
    let sdmc: String = match env.get_string(&sdmc) { Ok(s) => s.into(), Err(_) => return 0 };
    if RUNNING.swap(true, Ordering::SeqCst) {
        return 0;
    }
    STOP.store(false, Ordering::SeqCst);
    let spawned = std::thread::Builder::new().name("emu".into()).stack_size(64 << 20).spawn(move || {
        run(path, sdmc, nce != 0);
        RUNNING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
        return 0;
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_switchemu_Native_stop(_env: JNIEnv, _c: JClass) {
    STOP.store(true, Ordering::SeqCst);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_switchemu_Native_isRunning(_env: JNIEnv, _c: JClass) -> jboolean {
    RUNNING.load(Ordering::SeqCst) as jboolean
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_switchemu_Native_setButtons(_env: JNIEnv, _c: JClass, b: jlong) {
    BUTTONS.store(b as u64, Ordering::Relaxed);
}

/// Copies the latest frame into `out` (1280*720 ARGB) if newer than `seen`; returns the frame number.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_switchemu_Native_getFrame(env: JNIEnv, _c: JClass, out: JIntArray, seen: jlong) -> jlong {
    let f = FRAME.lock().unwrap();
    if f.1 > seen && !f.0.is_empty() {
        let _ = env.set_int_array_region(&out, 0, &f.0);
    }
    f.1
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_switchemu_Native_getLog<'a>(env: JNIEnv<'a>, _c: JClass) -> JString<'a> {
    let s = LOG.lock().unwrap().clone();
    env.new_string(s).unwrap_or_default()
}
