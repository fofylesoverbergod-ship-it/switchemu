//! NCA (Nintendo Content Archive) and NSP support: finds the Program NCA, decrypts it with the
//! user's own keys (prod.keys / title keys dumped from their console) and extracts the ExeFS.
//! Files are read piecewise; games are gigabytes.

use crate::crypto::{hex, xts_decrypt_nintendo, Aes128};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub struct Keys {
    map: HashMap<String, Vec<u8>>,
    /// rights id (hex, lowercase) -> encrypted title key
    title: HashMap<String, Vec<u8>>,
}

impl Keys {
    pub fn parse(text: &str) -> HashMap<String, Vec<u8>> {
        text.lines().filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_lowercase(), hex(v)?))
        }).collect()
    }

    /// Looks for prod.keys / title.keys: $SWITCHEMU_KEYS dir, next to the game, ~/.switch.
    pub fn find(game: &Path) -> Result<Keys, String> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Ok(d) = std::env::var("SWITCHEMU_KEYS") { dirs.push(d.into()); }
        if let Some(p) = game.parent().filter(|p| !p.starts_with("/proc")) { dirs.push(p.to_path_buf()); }
        if let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) { dirs.push(PathBuf::from(h).join(".switch")); }
        for d in &dirs {
            if let Ok(t) = std::fs::read_to_string(d.join("prod.keys")) {
                let title = std::fs::read_to_string(d.join("title.keys")).map(|t| Self::parse(&t)).unwrap_or_default();
                return Ok(Keys { map: Self::parse(&t), title });
            }
        }
        Err(format!("prod.keys not found (looked in {}); dump the keys from your own console", dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ")))
    }

    fn key16(&self, name: &str) -> Result<[u8; 16], String> {
        let v = self.map.get(name).ok_or(format!("key {name} missing from prod.keys"))?;
        v.as_slice().try_into().map_err(|_| format!("key {name} has the wrong length"))
    }
}

/// Random-access read-only data (RomFS image) exposed to the guest as IStorage.
pub trait Storage {
    fn size(&self) -> u64;
    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<(), String>;
}

impl Storage for Vec<u8> {
    fn size(&self) -> u64 { self.len() as u64 }
    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        let src = self.get(off as usize..off as usize + buf.len()).ok_or("read past the end of the storage")?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

/// A plain file (e.g. a RomFS image passed with --romfs).
pub struct FileStorage(pub File, pub u64);
impl Storage for FileStorage {
    fn size(&self) -> u64 { self.1 }
    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        self.0.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
        self.0.read_exact(buf).map_err(|e| e.to_string())
    }
}

/// A region of an NCA, decrypted with AES-CTR on the fly.
pub struct NcaStorage {
    file: File,
    /// absolute file offset of the NCA
    nca_off: u64,
    /// offset of the data inside the NCA
    start: u64,
    len: u64,
    key: Option<([u8; 16], [u8; 8])>,
}

impl Storage for NcaStorage {
    fn size(&self) -> u64 { self.len }
    fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        if off + buf.len() as u64 > self.len { return Err("read past the end of the RomFS".into()); }
        let abs = self.start + off;
        let a0 = abs & !15;
        let a1 = (abs + buf.len() as u64 + 15) & !15;
        let mut tmp = read_at(&mut self.file, self.nca_off + a0, (a1 - a0) as usize)?;
        if let Some((key, hi)) = &self.key {
            let mut ctr = [0u8; 16];
            ctr[..8].copy_from_slice(hi);
            ctr[8..].copy_from_slice(&(a0 >> 4).to_be_bytes());
            Aes128::new(key).ctr(ctr, &mut tmp);
        }
        let s = (abs - a0) as usize;
        buf.copy_from_slice(&tmp[s..s + buf.len()]);
        Ok(())
    }
}

/// A byte range of an underlying file.
#[derive(Clone, Copy)]
pub(crate) struct Span { pub off: u64, pub len: u64 }

pub(crate) fn read_at(f: &mut File, off: u64, len: usize) -> Result<Vec<u8>, String> {
    let mut b = vec![0u8; len];
    f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
    f.read_exact(&mut b).map_err(|e| format!("read {len:#x} bytes at {off:#x}: {e}"))?;
    Ok(b)
}

fn u32le(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }
fn u64le(b: &[u8], o: usize) -> u64 { u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) }

/// Lists a PFS0 inside the file at `base`: (name, span).
fn pfs0_entries(f: &mut File, base: u64) -> Result<Vec<(String, Span)>, String> {
    let h = read_at(f, base, 0x10)?;
    if &h[0..4] != b"PFS0" { return Err("not a PFS0".into()); }
    let (n, strsz) = (u32le(&h, 4) as usize, u32le(&h, 8) as usize);
    let tab = read_at(f, base + 0x10, n * 0x18 + strsz)?;
    let data = base + 0x10 + (n * 0x18 + strsz) as u64;
    let names = &tab[n * 0x18..];
    Ok((0..n).map(|k| {
        let e = &tab[k * 0x18..];
        let no = u32le(e, 0x10) as usize;
        let end = names[no..].iter().position(|&b| b == 0).map_or(names.len(), |p| no + p);
        (String::from_utf8_lossy(&names[no..end]).into_owned(), Span { off: data + u64le(e, 0), len: u64le(e, 8) })
    }).collect())
}

struct NcaInfo {
    content_type: u8,
    header: Vec<u8>,
    span: Span,
}

fn nca_header(f: &mut File, span: Span, keys: &Keys) -> Result<NcaInfo, String> {
    let hk = keys.map.get("header_key").ok_or("key header_key missing from prod.keys")?;
    if hk.len() != 32 { return Err("header_key must be 32 bytes".into()); }
    let mut h = read_at(f, span.off, 0xC00)?;
    let (k1, k2): ([u8; 16], [u8; 16]) = (hk[..16].try_into().unwrap(), hk[16..].try_into().unwrap());
    xts_decrypt_nintendo(&k1, &k2, &mut h, 0x200, 0);
    match &h[0x200..0x204] {
        b"NCA3" => {}
        b"NCA2" => return Err("NCA2 (very old format) is not supported".into()),
        _ => return Err("NCA header did not decrypt (wrong header_key?)".into()),
    }
    Ok(NcaInfo { content_type: h[0x205], header: h, span })
}

/// Decrypts and returns the ExeFS (a PFS0) of a Program NCA.
fn nca_exefs(f: &mut File, nca: &NcaInfo, keys: &Keys, tickets: &HashMap<String, Vec<u8>>) -> Result<(Vec<u8>, Option<NcaStorage>), String> {
    let h = &nca.header;
    let keygen = h[0x206].max(h[0x220]);
    let mkey = keygen.saturating_sub(1);
    let rights = &h[0x230..0x240];
    // content key for AES-CTR sections
    let ctr_key: [u8; 16] = if rights.iter().any(|&b| b != 0) {
        let rid: String = rights.iter().map(|b| format!("{b:02x}")).collect();
        let enc = tickets.get(&rid).or_else(|| keys.title.get(&rid)).ok_or(format!("title key for rights id {rid} not found (no ticket in the NSP, not in title.keys)"))?;
        let mut tk: [u8; 16] = enc.as_slice().try_into().map_err(|_| "bad title key length")?;
        Aes128::new(&keys.key16(&format!("titlekek_{mkey:02x}"))?).decrypt(&mut tk);
        tk
    } else {
        let kidx = h[0x207];
        let kak = keys.key16(&format!("key_area_key_{}_{mkey:02x}", ["application", "ocean", "system"].get(kidx as usize).copied().unwrap_or("application")))?;
        let mut area = h[0x300..0x340].to_vec();
        Aes128::new(&kak).ecb_decrypt(&mut area);
        area[0x20..0x30].try_into().unwrap()
    };
    // RomFS: IVFC section; level 6 (index 5) holds the RomFS image
    let mut romfs = None;
    for sec in 0..4 {
        let st = u32le(h, 0x240 + sec * 0x10) as u64 * 0x200;
        let en = u32le(h, 0x244 + sec * 0x10) as u64 * 0x200;
        if en <= st { continue; }
        let fs = &h[0x400 + sec * 0x200..0x600 + sec * 0x200];
        if fs[2] != 0 || fs[3] != 3 { continue; }
        let lvl = 0x8 + 0x10 + 5 * 0x18;
        let (off, len) = (u64le(fs, lvl), u64le(fs, lvl + 8));
        let mut hi = [0u8; 8];
        for i in 0..8 { hi[i] = fs[0x140 + 7 - i]; }
        let key = match fs[4] { 1 => None, 3 => Some((ctr_key, hi)), e => return Err(format!("RomFS encryption type {e} not supported")) };
        let file = f.try_clone().map_err(|e| e.to_string())?;
        romfs = Some(NcaStorage { file, nca_off: nca.span.off, start: st + off, len, key });
        break;
    }
    for sec in 0..4 {
        let st = u32le(h, 0x240 + sec * 0x10) as u64 * 0x200;
        let en = u32le(h, 0x244 + sec * 0x10) as u64 * 0x200;
        if en <= st { continue; }
        let fs = &h[0x400 + sec * 0x200..0x600 + sec * 0x200];
        let (fs_type, hash_type, enc) = (fs[2], fs[3], fs[4]);
        if fs_type != 1 || hash_type != 2 { continue; } // PFS0 with SHA-256 hash table
        let pfs_off = u64le(fs, 0x8 + 0x38);
        let pfs_len = u64le(fs, 0x8 + 0x40);
        let abs = st + pfs_off;
        let mut data = read_at(f, nca.span.off + abs, pfs_len as usize)?;
        match enc {
            1 => {}
            3 => {
                let mut ctr = [0u8; 16];
                for i in 0..8 { ctr[i] = fs[0x140 + 7 - i]; }
                ctr[8..].copy_from_slice(&(abs >> 4).to_be_bytes());
                // abs must be 16-byte aligned (it is: PFS0 offsets are block aligned)
                Aes128::new(&ctr_key).ctr(ctr, &mut data);
            }
            e => return Err(format!("NCA section encryption type {e} not supported")),
        }
        if &data[0..4] == b"PFS0" {
            let names = crate::nso::pfs0(&data)?;
            if names.iter().any(|(n, _)| n == "main") { return Ok((data, romfs)); }
        } else {
            return Err("ExeFS did not decrypt (wrong keys for this game's key generation?)".into());
        }
    }
    Err("no ExeFS section in the Program NCA".into())
}

/// Loads the ExeFS of a game from an .nsp or a single .nca file.
pub fn load_exefs(path: &Path) -> Result<(Vec<u8>, Option<NcaStorage>), String> {
    let keys = Keys::find(path)?;
    let mut f = open_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let mut tickets = HashMap::new();
    let mut ncas = Vec::new();
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).map_err(|e| e.to_string())?;
    if &magic == b"PFS0" {
        for (name, span) in pfs0_entries(&mut f, 0)? {
            if name.ends_with(".tik") {
                let t = read_at(&mut f, span.off, 0x2C0.min(span.len as usize))?;
                if t.len() >= 0x2B0 {
                    let rid: String = t[0x2A0..0x2B0].iter().map(|b| format!("{b:02x}")).collect();
                    tickets.insert(rid, t[0x180..0x190].to_vec());
                }
            } else if name.ends_with(".nca") {
                ncas.push(span);
            }
        }
    } else {
        ncas.push(Span { off: 0, len });
    }
    exefs_from_ncas(&mut f, ncas, &keys, &tickets)
}

pub(crate) fn exefs_from_ncas(f: &mut File, ncas: Vec<Span>, keys: &Keys, tickets: &HashMap<String, Vec<u8>>) -> Result<(Vec<u8>, Option<NcaStorage>), String> {
    let mut last_err = String::from("no NCA files found");
    for span in ncas {
        match nca_header(f, span, keys) {
            Ok(info) if info.content_type == 0 => match nca_exefs(f, &info, keys, tickets) {
                Ok(x) => return Ok(x),
                Err(e) => last_err = e,
            },
            Ok(_) => {}
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Reads an executable for `boot`: NRO/NSO/PFS0 as-is, NSP/NCA through decryption.
pub fn read_executable(path: &Path) -> Result<Vec<u8>, String> {
    Ok(load_game(path)?.0)
}

/// Loads a game: (executable bytes for `boot`, RomFS if the container has one).
pub fn load_game(path: &Path) -> Result<(Vec<u8>, Option<Box<dyn Storage>>), String> {
    let boxed = |(x, r): (Vec<u8>, Option<NcaStorage>)| (x, r.map(|r| Box::new(r) as Box<dyn Storage>));
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if ext == "nca" {
        return load_exefs(path).map(boxed);
    }
    if ext == "xci" {
        return crate::xci::load(path).map(boxed);
    }
    // NSP: a PFS0 whose files are NCAs (detected by content: Android passes /proc/self/fd paths)
    if let Ok(mut f) = open_file(path) {
        let mut magic = [0u8; 4];
        if f.read_exact(&mut magic).is_ok() && &magic == b"PFS0" {
            if let Ok(entries) = pfs0_entries(&mut f, 0) {
                if entries.iter().any(|(n, _)| n.ends_with(".nca")) { return load_exefs(path).map(boxed); }
            }
        }
    }
    Ok((std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?, None))
}

/// Opens a file; `/proc/self/fd/N` (an Android content-provider descriptor that some systems
/// refuse to reopen by path) is duplicated directly instead.
pub fn open_file(path: &Path) -> std::io::Result<File> {
    match File::open(path) {
        Ok(f) => Ok(f),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        Err(e) => {
            use std::os::fd::FromRawFd;
            let fd: i32 = path.to_str().and_then(|p| p.strip_prefix("/proc/self/fd/")).and_then(|n| n.parse().ok()).ok_or(e)?;
            let d = unsafe { libc::dup(fd) };
            if d < 0 { return Err(std::io::Error::last_os_error()); }
            unsafe { libc::lseek(d, 0, libc::SEEK_SET) };
            Ok(unsafe { File::from_raw_fd(d) })
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        Err(e) => Err(e),
    }
}
