//! Audio: audout (PCM16 buffer queue) consumed in real time at 48 kHz, mixed into a host sink.
//! The sink is drained by the Android AAudio callback, or captured to a WAV file (--wav).

use crate::mem::Memory;
use std::collections::VecDeque;
use std::sync::Mutex;

pub const RATE: u32 = 48_000;
/// Stereo frames per 1/60 s.
pub const FRAMES_PER_VSYNC: usize = (RATE / 60) as usize;

/// Interleaved stereo i16 waiting for the host device.
pub static SINK: Mutex<VecDeque<i16>> = Mutex::new(VecDeque::new());
const SINK_MAX: usize = (RATE as usize / 4) * 2; // 250 ms

pub struct OutBuf { pub tag: u64, pub ptr: u64, pub size: u64, pub pos: u64 }

pub struct AudioOut {
    pub started: bool,
    pub channels: u32,
    pub queue: VecDeque<OutBuf>,
    pub released: Vec<u64>,
    pub event: u32,
    pub played: u64,
    pub volume: f32,
}

#[derive(Default)]
pub struct Audio {
    pub outs: Vec<AudioOut>,
    pub capture: Option<Vec<i16>>,
    /// extra stereo frames mixed in this tick by other sources
    pub mix: Vec<i32>,
    pub renderers: Vec<crate::audren::Renderer>,
}

impl Audio {
    pub fn open(&mut self, channels: u32, event: u32) -> usize {
        self.outs.push(AudioOut { started: false, channels: channels.clamp(1, 2), queue: VecDeque::new(), released: Vec::new(), event, played: 0, volume: 1.0 });
        self.outs.len() - 1
    }

    /// Advances all streams by one vsync worth of audio; returns events to signal.
    pub fn tick(&mut self, mem: &mut Memory) -> Vec<u32> {
        let mut mix = std::mem::take(&mut self.mix);
        mix.resize(FRAMES_PER_VSYNC * 2, 0);
        let mut signal = Vec::new();
        for r in &mut self.renderers {
            r.render(mem, &mut mix, FRAMES_PER_VSYNC);
            signal.push(r.event);
        }
        for o in &mut self.outs {
            if !o.started { continue; }
            let ch = o.channels as usize;
            let mut frame = 0;
            while frame < FRAMES_PER_VSYNC {
                let Some(b) = o.queue.front_mut() else { break };
                let fsize = 2 * ch as u64;
                let avail = ((b.size - b.pos) / fsize) as usize;
                let n = avail.min(FRAMES_PER_VSYNC - frame);
                if n > 0 {
                    let mut raw = vec![0u8; n * fsize as usize];
                    let _ = mem.read(b.ptr + b.pos, &mut raw);
                    for i in 0..n {
                        let s = |c: usize| i16::from_le_bytes([raw[(i * ch + c) * 2], raw[(i * ch + c) * 2 + 1]]) as f32 * o.volume;
                        let (l, r) = if ch == 1 { (s(0), s(0)) } else { (s(0), s(1)) };
                        mix[(frame + i) * 2] += l as i32;
                        mix[(frame + i) * 2 + 1] += r as i32;
                    }
                    b.pos += n as u64 * fsize;
                    frame += n;
                    o.played += n as u64;
                }
                if b.size - b.pos < fsize {
                    let b = o.queue.pop_front().unwrap();
                    o.released.push(b.tag);
                    if !signal.contains(&o.event) { signal.push(o.event); }
                }
            }
        }
        let out: Vec<i16> = mix.iter().map(|&v| v.clamp(-32768, 32767) as i16).collect();
        if let Some(c) = &mut self.capture {
            c.extend_from_slice(&out);
        }
        if self.outs.iter().any(|o| o.started) || self.renderers.iter().any(|r| r.started) {
            let mut s = SINK.lock().unwrap();
            s.extend(out);
            while s.len() > SINK_MAX { s.pop_front(); }
        }
        signal
    }
}

/// Pulls `n` interleaved stereo samples for the host device (silence when starved).
pub fn drain(out: &mut [i16]) {
    let mut s = SINK.lock().unwrap();
    for v in out.iter_mut() { *v = s.pop_front().unwrap_or(0); }
}

pub fn write_wav(path: &str, samples: &[i16]) -> std::io::Result<()> {
    let mut d = Vec::with_capacity(44 + samples.len() * 2);
    let bytes = (samples.len() * 2) as u32;
    d.extend(b"RIFF"); d.extend((36 + bytes).to_le_bytes()); d.extend(b"WAVEfmt ");
    d.extend(16u32.to_le_bytes()); d.extend(1u16.to_le_bytes()); d.extend(2u16.to_le_bytes());
    d.extend(RATE.to_le_bytes()); d.extend((RATE * 4).to_le_bytes()); d.extend(4u16.to_le_bytes()); d.extend(16u16.to_le_bytes());
    d.extend(b"data"); d.extend(bytes.to_le_bytes());
    for s in samples { d.extend(s.to_le_bytes()); }
    std::fs::write(path, d)
}

/// Android output through AAudio (loaded at runtime; no link-time dependency).
#[cfg(target_os = "android")]
pub fn start_android_output() -> Result<(), String> {
    use std::ffi::c_void;
    type Builder = *mut c_void;
    type Stream = *mut c_void;
    type Cb = extern "C" fn(Stream, *mut c_void, *mut c_void, i32) -> i32;
    extern "C" fn callback(_s: Stream, _u: *mut c_void, data: *mut c_void, frames: i32) -> i32 {
        let out = unsafe { std::slice::from_raw_parts_mut(data as *mut i16, frames as usize * 2) };
        drain(out);
        0 // AAUDIO_CALLBACK_RESULT_CONTINUE
    }
    unsafe {
        let lib = libc::dlopen(c"libaaudio.so".as_ptr(), libc::RTLD_NOW);
        if lib.is_null() { return Err("libaaudio.so not available (Android 8+ needed)".into()); }
        let sym = |n: &std::ffi::CStr| { let p = libc::dlsym(lib, n.as_ptr()); if p.is_null() { Err(format!("AAudio: missing {n:?}")) } else { Ok(p) } };
        let create: extern "C" fn(*mut Builder) -> i32 = std::mem::transmute(sym(c"AAudio_createStreamBuilder")?);
        let set_i32 = |n: &std::ffi::CStr| -> Result<extern "C" fn(Builder, i32), String> { Ok(std::mem::transmute(sym(n)?)) };
        let set_cb: extern "C" fn(Builder, Cb, *mut c_void) = std::mem::transmute(sym(c"AAudioStreamBuilder_setDataCallback")?);
        let open: extern "C" fn(Builder, *mut Stream) -> i32 = std::mem::transmute(sym(c"AAudioStreamBuilder_openStream")?);
        let start: extern "C" fn(Stream) -> i32 = std::mem::transmute(sym(c"AAudioStream_requestStart")?);
        let mut b: Builder = std::ptr::null_mut();
        if create(&mut b) != 0 { return Err("AAudio_createStreamBuilder failed".into()); }
        set_i32(c"AAudioStreamBuilder_setFormat")?(b, 1); // PCM_I16
        set_i32(c"AAudioStreamBuilder_setChannelCount")?(b, 2);
        set_i32(c"AAudioStreamBuilder_setSampleRate")?(b, RATE as i32);
        set_i32(c"AAudioStreamBuilder_setPerformanceMode")?(b, 12); // LOW_LATENCY
        set_cb(b, callback, std::ptr::null_mut());
        let mut s: Stream = std::ptr::null_mut();
        let r = open(b, &mut s);
        if r != 0 { return Err(format!("AAudio openStream failed: {r}")); }
        let r = start(s);
        if r != 0 { return Err(format!("AAudio requestStart failed: {r}")); }
    }
    Ok(())
}
