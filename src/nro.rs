// NRO (Switch homebrew executable) loader.
use crate::mem::Memory;

pub struct Loaded {
    pub entry: u64,
    pub image_end: u64,
    pub text: (u64, u64), // (start, end) of the code segment
}

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

pub fn load(file: &[u8], mem: &mut Memory, base: u64) -> Result<Loaded, String> {
    if file.len() < 0x80 || &file[0x10..0x14] != b"NRO0" {
        return Err("not an NRO file (missing NRO0 magic)".into());
    }
    let size = u32le(file, 0x18) as usize;
    let seg = |i: usize| (u32le(file, 0x20 + i * 8) as usize, u32le(file, 0x24 + i * 8) as usize);
    let (text, ro, data) = (seg(0), seg(1), seg(2));
    let bss = u32le(file, 0x38) as usize;
    if size > file.len() {
        return Err(format!("NRO truncated: header says {size} bytes, file has {}", file.len()));
    }
    let total = (data.0 + data.1 + bss + 0xFFF) & !0xFFF;
    let mapped = (total.max(size) + 0xFFF) & !0xFFF;
    mem.map(base, mapped);
    for (off, sz) in [text, ro, data] {
        mem.write(base + off as u64, &file[off..off + sz]).map_err(|f| format!("load fault {:x}", f.0))?;
    }
    Ok(Loaded { entry: base + text.0 as u64, image_end: base + mapped as u64, text: (base + text.0 as u64, base + (text.0 + text.1) as u64) })
}
