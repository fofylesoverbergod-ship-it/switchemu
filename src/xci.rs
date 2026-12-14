//! XCI (game card image): root HFS0 -> "secure" partition -> NCAs (decrypted like an NSP).
use crate::nca::{exefs_from_ncas, read_at, Keys, NcaStorage, Span};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

fn u32le(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }
fn u64le(b: &[u8], o: usize) -> u64 { u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) }

/// Lists an HFS0 partition at `base`: (name, span).
pub(crate) fn hfs0(f: &mut File, base: u64) -> Result<Vec<(String, Span)>, String> {
    let h = read_at(f, base, 0x10)?;
    if &h[0..4] != b"HFS0" { return Err(format!("no HFS0 partition at {base:#x}")); }
    let (n, strsz) = (u32le(&h, 4) as usize, u32le(&h, 8) as usize);
    let tab = read_at(f, base + 0x10, n * 0x40 + strsz)?;
    let data = base + 0x10 + (n * 0x40 + strsz) as u64;
    let names = &tab[n * 0x40..];
    Ok((0..n).map(|k| {
        let e = &tab[k * 0x40..];
        let no = u32le(e, 0x10) as usize;
        let end = names[no..].iter().position(|&b| b == 0).map_or(names.len(), |p| no + p);
        (String::from_utf8_lossy(&names[no..end]).into_owned(), Span { off: data + u64le(e, 0), len: u64le(e, 8) })
    }).collect())
}

pub fn load(path: &Path) -> Result<(Vec<u8>, Option<NcaStorage>), String> {
    let keys = Keys::find(path)?;
    let mut f = crate::nca::open_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let head = read_at(&mut f, 0x100, 0x100)?;
    if &head[0..4] != b"HEAD" { return Err("not an XCI (missing HEAD magic)".into()); }
    let root = u64le(&head, 0x30);
    let parts = hfs0(&mut f, root)?;
    let secure = parts.iter().find(|(n, _)| n == "secure").ok_or("XCI has no secure partition")?.1;
    let ncas: Vec<Span> = hfs0(&mut f, secure.off)?.into_iter().filter(|(n, _)| n.ends_with(".nca")).map(|(_, s)| s).collect();
    exefs_from_ncas(&mut f, ncas, &keys, &HashMap::new())
}
