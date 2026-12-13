//! NSO (Switch system/game executable) and PFS0 (ExeFS / NSP container) loading.
use crate::mem::Memory;
use crate::nro::Loaded;

fn u32le(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }
fn u64le(b: &[u8], o: usize) -> u64 { u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) }

/// LZ4 block decompression (no frame header).
pub fn lz4_block(src: &[u8], out_size: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(out_size);
    let mut i = 0;
    let err = || "corrupt LZ4 data".to_string();
    while i < src.len() {
        let token = src[i];
        i += 1;
        let mut lit = (token >> 4) as usize;
        if lit == 15 {
            loop { let b = *src.get(i).ok_or_else(err)?; i += 1; lit += b as usize; if b != 255 { break; } }
        }
        out.extend_from_slice(src.get(i..i + lit).ok_or_else(err)?);
        i += lit;
        if i >= src.len() { break; } // last sequence has literals only
        let off = u16::from_le_bytes([src[i], *src.get(i + 1).ok_or_else(err)?]) as usize;
        i += 2;
        if off == 0 || off > out.len() { return Err(err()); }
        let mut len = (token & 15) as usize;
        if len == 15 {
            loop { let b = *src.get(i).ok_or_else(err)?; i += 1; len += b as usize; if b != 255 { break; } }
        }
        len += 4;
        let start = out.len() - off;
        for k in 0..len { let b = out[start + k]; out.push(b); }
    }
    if out.len() != out_size { return Err(format!("LZ4 size mismatch: {} != {out_size}", out.len())); }
    Ok(out)
}

/// Loads one NSO at `base`. Returns the loaded image (entry = start of .text).
pub fn load(file: &[u8], mem: &mut Memory, base: u64) -> Result<Loaded, String> {
    if file.len() < 0x100 || &file[0..4] != b"NSO0" {
        return Err("not an NSO file (missing NSO0 magic)".into());
    }
    let flags = u32le(file, 0xC);
    let bss = u32le(file, 0x3C) as usize;
    let mut end = 0usize;
    let mut segs = Vec::new();
    for k in 0..3 {
        let h = 0x10 + k * 0x10;
        let (foff, moff, size) = (u32le(file, h) as usize, u32le(file, h + 4) as usize, u32le(file, h + 8) as usize);
        let csize = u32le(file, 0x60 + k * 4) as usize;
        let raw = file.get(foff..foff + if flags >> k & 1 == 1 { csize } else { size }).ok_or("NSO segment out of file")?;
        let data = if flags >> k & 1 == 1 { lz4_block(raw, size)? } else { raw.to_vec() };
        end = end.max(moff + size);
        segs.push((moff, data));
    }
    let data_end = segs[2].0 + segs[2].1.len();
    let total = ((data_end + bss).max(end) + 0xFFF) & !0xFFF;
    mem.map(base, total);
    for (moff, data) in &segs {
        mem.write(base + *moff as u64, data).map_err(|f| format!("NSO load fault {:x}", f.0))?;
    }
    let text = (base + segs[0].0 as u64, base + (segs[0].0 + segs[0].1.len()) as u64);
    Ok(Loaded { entry: text.0, image_end: base + total as u64, text })
}

/// PFS0 container: (name, data) for each file.
pub fn pfs0(file: &[u8]) -> Result<Vec<(String, &[u8])>, String> {
    if file.len() < 0x10 || &file[0..4] != b"PFS0" { return Err("not a PFS0 container".into()); }
    let n = u32le(file, 4) as usize;
    let strsz = u32le(file, 8) as usize;
    let st = 0x10 + n * 0x18;
    let data = st + strsz;
    let mut out = Vec::new();
    for k in 0..n {
        let e = 0x10 + k * 0x18;
        let (off, size, name_off) = (u64le(file, e) as usize, u64le(file, e + 8) as usize, u32le(file, e + 0x10) as usize);
        let names = file.get(st..st + strsz).ok_or("PFS0 string table out of file")?;
        let name_end = names[name_off..].iter().position(|&b| b == 0).map_or(names.len(), |p| name_off + p);
        let name = String::from_utf8_lossy(&names[name_off..name_end]).into_owned();
        let body = file.get(data + off..data + off + size).ok_or("PFS0 entry out of file")?;
        out.push((name, body));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lz4_roundtrip_literals_and_match() {
        // "abcabcabcabc": 3 literals then a match of 9 at offset 3
        let src = [0x35, b'a', b'b', b'c', 3, 0];
        assert_eq!(lz4_block(&src, 12).unwrap(), b"abcabcabcabc");
    }
}
