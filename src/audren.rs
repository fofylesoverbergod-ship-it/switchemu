//! audren: the audio renderer most games use. RequestUpdate is parsed (header-driven section
//! sizes), voices are played from their 4-slot wave buffer rings (PCM8/16/float, DSP-ADPCM),
//! resampled to 48 kHz and mixed to stereo through the voice channel mix volumes.

use crate::mem::Memory;

const HEADER: usize = 0x40;
const MEMPOOL_IN: usize = 0x20;
const CHANNEL_IN: usize = 0x70;
const VOICE_IN: usize = 0x170;
const EFFECT_IN: usize = 0xC0;
const BEHAVIOR_OUT: usize = 0xB0;
const REV5: u32 = 0x3556_4552;

#[derive(Clone, Copy, Default)]
struct WaveBuf { addr: u64, size: u64, start: i32, end: i32, looping: bool, eos: bool, ctx: u64, valid: bool }

#[derive(Clone, Default)]
struct Voice {
    used: bool,
    playing: bool,
    format: u8,
    rate: u32,
    channels: usize,
    pitch: f32,
    volume: f32,
    channel_ids: [u32; 6],
    extra: u64,
    bufs: [WaveBuf; 4],
    cur: usize,
    pos: i64, // sample index within the current buffer
    started_buf: bool,
    consumed: u32,
    played: u64,
    hist: [i32; 2],
    coefs: [i32; 16],
    frac: f64,
    prev: [f32; 6],
    next: [f32; 6],
    primed: bool,
}

pub struct Renderer {
    pub started: bool,
    pub event: u32,
    pub rate: u32,
    voices: Vec<Voice>,
    channels: Vec<[f32; 24]>,
    frames: u64,
}

impl Renderer {
    pub fn new(event: u32, rate: u32, voices: usize) -> Self {
        Renderer { started: false, event, rate, voices: vec![Voice::default(); voices.min(1024)], channels: vec![[0.0; 24]; voices.min(1024)], frames: 0 }
    }

    /// Handles RequestUpdate: reads the input parameters, returns the output parameters.
    pub fn update(&mut self, mem: &mut Memory, inp: &[u8], out_cap: usize) -> Result<Vec<u8>, String> {
        if inp.len() < HEADER { return Err("audren: input too small".into()); }
        let u32at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let u64at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let f32at = |b: &[u8], o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let rev = u32at(inp, 0);
        let sz = |i: usize| u32at(inp, 4 + 4 * i) as usize;
        let (behavior, mempools, voices, channels, effects) = (sz(0), sz(1), sz(2), sz(3), sz(4));
        let sinks = sz(6);
        let get = |o: usize, n: usize| inp.get(o..o + n).ok_or("audren: truncated input");
        let mut off = HEADER + behavior;
        // memory pools
        let n_pools = mempools / MEMPOOL_IN;
        let mut out_pools = Vec::with_capacity(n_pools * 0x10);
        for i in 0..n_pools {
            let p = get(off + i * MEMPOOL_IN, MEMPOOL_IN)?;
            let st = match u32at(p, 0x10) { 4 => 5, 2 => 3, s => s };
            out_pools.extend(st.to_le_bytes());
            out_pools.extend([0u8; 12]);
        }
        off += mempools;
        // voice channel resources: mix volumes
        for i in 0..channels / CHANNEL_IN {
            let c = get(off + i * CHANNEL_IN, CHANNEL_IN)?;
            let id = u32at(c, 0) as usize;
            if id < self.channels.len() && c[0x64] != 0 {
                for k in 0..24 { self.channels[id][k] = f32at(c, 4 + 4 * k); }
            }
        }
        off += channels;
        // voices
        let n_voices = voices / VOICE_IN;
        let mut out_voices = Vec::with_capacity(n_voices * 0x10);
        for i in 0..n_voices {
            let v = get(off + i * VOICE_IN, VOICE_IN)?;
            let id = i; // entries are per voice slot; unused slots carry id 0
            if id >= self.voices.len() { self.voices.resize(id + 1, Voice::default()); }
            let vs = &mut self.voices[id];
            let (is_new, used) = (v[8] != 0, v[9] != 0);
            if is_new { *vs = Voice::default(); }
            vs.used = used;
            if used {
                vs.playing = v[0xA] == 0;
                vs.format = v[0xB];
                vs.rate = u32at(v, 0xC).max(1);
                vs.channels = (u32at(v, 0x18) as usize).clamp(1, 6);
                vs.pitch = f32at(v, 0x1C);
                vs.volume = f32at(v, 0x20);
                vs.extra = u64at(v, 0x48);
                for c in 0..6 { vs.channel_ids[c] = u32at(v, 0x140 + 4 * c); }
                if vs.format == 6 && vs.extra != 0 && u64at(v, 0x50) >= 32 {
                    let mut co = [0u8; 32];
                    let _ = mem.read(vs.extra, &mut co);
                    for k in 0..16 { vs.coefs[k] = i16::from_le_bytes([co[2 * k], co[2 * k + 1]]) as i32; }
                }
                for s in 0..4 {
                    let w = &v[0x60 + s * 0x38..0x60 + (s + 1) * 0x38];
                    if w[0x1A] == 0 {
                        vs.bufs[s] = WaveBuf {
                            addr: u64at(w, 0), size: u64at(w, 8), start: u32at(w, 0x10) as i32, end: u32at(w, 0x14) as i32,
                            looping: w[0x18] != 0, eos: w[0x19] != 0, ctx: u64at(w, 0x20), valid: u64at(w, 0) != 0,
                        };
                    }
                }
            }
            if std::env::var_os("AUDREN_TRACE").is_some() {
                eprintln!("[audren] voice {id} new={is_new} used={used} play={} fmt={} rate={} ch={} vol={} pitch={} chids={:?} bufs={:?} sent={:?}",
                    vs.playing, vs.format, vs.rate, vs.channels, vs.volume, vs.pitch, &vs.channel_ids[..vs.channels],
                    vs.bufs.iter().map(|b| (b.valid, b.start, b.end)).collect::<Vec<_>>(), (0..4).map(|s| v[0x60 + s * 0x38 + 0x1A]).collect::<Vec<_>>());
            }
            out_voices.extend(vs.played.to_le_bytes());
            out_voices.extend(vs.consumed.to_le_bytes());
            out_voices.extend(0u32.to_le_bytes());
        }
        off += voices;
        let n_effects = effects / EFFECT_IN;
        let n_sinks = sinks / 0x140;
        let render_info = rev >= REV5;
        let mut out = vec![0u8; HEADER];
        out.extend(&out_pools);
        out.extend(&out_voices);
        out.extend(vec![0u8; n_effects * 0x10]);
        out.extend(vec![0u8; n_sinks * 0x20]);
        out.extend([0u8; 0x10]); // performance
        out.extend([0u8; BEHAVIOR_OUT]);
        let mut hdr_sizes = [BEHAVIOR_OUT, out_pools.len(), out_voices.len(), 0, n_effects * 0x10, 0, n_sinks * 0x20, 0x10];
        let _ = &mut hdr_sizes;
        if render_info && out.len() + 0x10 <= out_cap {
            out.extend(self.frames.to_le_bytes());
            out.extend([0u8; 8]);
            out[0x28..0x2C].copy_from_slice(&0x10u32.to_le_bytes());
        }
        out[0..4].copy_from_slice(&rev.to_le_bytes());
        for (k, s) in hdr_sizes.iter().enumerate() { out[4 + 4 * k..8 + 4 * k].copy_from_slice(&(*s as u32).to_le_bytes()); }
        let total = out.len() as u32;
        out[0x3C..0x40].copy_from_slice(&total.to_le_bytes());
        let _ = off;
        Ok(out)
    }

    /// Renders `n` stereo frames at 48 kHz and adds them to `mix`.
    pub fn render(&mut self, mem: &mut Memory, mix: &mut [i32], n: usize) {
        self.frames += 1;
        if !self.started { return; }
        for vi in 0..self.voices.len() {
            if !self.voices[vi].used || !self.voices[vi].playing { continue; }
            let mut vol = [[0f32; 2]; 6];
            {
                let v = &self.voices[vi];
                for c in 0..v.channels {
                    let ch = v.channel_ids[c] as usize;
                    let m = self.channels.get(ch).copied().unwrap_or([0.0; 24]);
                    vol[c] = [m[0] * v.volume, m[1] * v.volume];
                }
            }
            let v = &mut self.voices[vi];
            let step = v.rate as f64 * v.pitch.max(0.0) as f64 / 48_000.0;
            if !v.primed {
                v.next = next_sample(v, mem).unwrap_or([0.0; 6]);
                v.prev = v.next;
                v.primed = true;
            }
            for f in 0..n {
                while v.frac >= 1.0 {
                    v.prev = v.next;
                    match next_sample(v, mem) {
                        Some(s) => v.next = s,
                        None => { v.playing = false; v.next = [0.0; 6]; }
                    }
                    v.frac -= 1.0;
                }
                let t = v.frac as f32;
                let (mut l, mut r) = (0f32, 0f32);
                for c in 0..v.channels {
                    let s = v.prev[c] + (v.next[c] - v.prev[c]) * t;
                    l += s * vol[c][0];
                    r += s * vol[c][1];
                }
                mix[2 * f] += l as i32;
                mix[2 * f + 1] += r as i32;
                v.frac += step;
                if !v.playing { break; }
            }
        }
    }
}

/// Decodes the next input sample frame of a voice, walking its wave buffer ring.
fn next_sample(v: &mut Voice, mem: &mut Memory) -> Option<[f32; 6]> {
    for _ in 0..8 {
        let b = v.bufs[v.cur];
        if !b.valid { return None; }
        if !v.started_buf {
            v.pos = b.start as i64;
            v.started_buf = true;
            if v.format == 6 && b.ctx != 0 {
                let mut c = [0u8; 6];
                let _ = mem.read(b.ctx, &mut c);
                v.hist = [i16::from_le_bytes([c[2], c[3]]) as i32, i16::from_le_bytes([c[4], c[5]]) as i32];
            }
        }
        let bps: u64 = match v.format { 1 => 1, 2 => 2, 5 => 4, _ => 0 };
        let fits = if v.format == 6 { (v.pos as u64 / 14 + 1) * 8 <= b.size } else { (v.pos as u64 + 1) * v.channels as u64 * bps <= b.size };
        if v.pos < b.end as i64 && fits {
            let mut out = [0f32; 6];
            let ch = v.channels;
            let i = v.pos as u64;
            match v.format {
                1 => for c in 0..ch { out[c] = mem.read_n(b.addr + i * ch as u64 + c as u64, 1).unwrap_or(0) as u8 as i8 as f32 * 256.0; },
                2 => for c in 0..ch { out[c] = mem.read_n(b.addr + (i * ch as u64 + c as u64) * 2, 2).unwrap_or(0) as u16 as i16 as f32; },
                5 => for c in 0..ch { out[c] = f32::from_bits(mem.read_n(b.addr + (i * ch as u64 + c as u64) * 4, 4).unwrap_or(0) as u32) * 32767.0; },
                6 => out[0] = adpcm_sample(v, mem, b.addr, i) as f32,
                _ => {}
            }
            v.pos += 1;
            v.played += 1;
            return Some(out);
        }
        // buffer finished
        if b.looping {
            v.pos = b.start as i64;
            continue;
        }
        v.bufs[v.cur].valid = false;
        v.consumed += 1;
        v.cur = (v.cur + 1) % 4;
        v.started_buf = false;
        if b.eos { return None; }
    }
    None
}

/// DSP-ADPCM: 8-byte frames of a header (predictor << 4 | scale) and 14 4-bit samples.
fn adpcm_sample(v: &mut Voice, mem: &mut Memory, addr: u64, i: u64) -> i32 {
    let frame = addr + (i / 14) * 8;
    let k = i % 14;
    let hdr = mem.read_n(frame, 1).unwrap_or(0) as u8;
    let byte = mem.read_n(frame + 1 + k / 2, 1).unwrap_or(0) as u8;
    let nib = if k % 2 == 0 { byte >> 4 } else { byte & 15 };
    adpcm_step(&mut v.hist, &v.coefs, hdr, nib)
}

fn adpcm_step(hist: &mut [i32; 2], coefs: &[i32; 16], hdr: u8, nib: u8) -> i32 {
    let scale = 1i32 << (hdr & 15);
    let p = ((hdr >> 4) & 7) as usize;
    let (c1, c2) = (coefs[2 * p], coefs[2 * p + 1]);
    let n = ((nib as i32) << 28) >> 28;
    let s = (((n * scale) << 11) + c1 * hist[0] + c2 * hist[1] + 1024) >> 11;
    let s = s.clamp(-32768, 32767);
    hist[1] = hist[0];
    hist[0] = s;
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adpcm_decode() {
        // predictor 0 = (2048, 0): each sample = previous + nibble * scale
        let mut coefs = [0i32; 16];
        coefs[0] = 2048;
        let mut h = [0i32; 2];
        let hdr = 0x02; // scale 4
        assert_eq!(adpcm_step(&mut h, &coefs, hdr, 1), 4);
        assert_eq!(adpcm_step(&mut h, &coefs, hdr, 3), 16);
        assert_eq!(adpcm_step(&mut h, &coefs, hdr, 0xF), 12); // -1 * 4
        // clamping
        let mut h2 = [32760, 0];
        assert_eq!(adpcm_step(&mut h2, &coefs, 0x0B, 7), 32767);
    }
}
