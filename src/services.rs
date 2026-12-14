// HLE service implementations. Each object has a `kind`: a service name for sessions from sm,
// or "<parent kind>#<cmd>" for sub-interfaces returned by a command.
use crate::ipc::{Reply, Req};
use crate::kernel::{Kernel, Obj};
use crate::mem::Memory;

fn write_out(mem: &mut Memory, req: &Req, data: &[u8]) -> Result<(), String> {
    let (addr, size) = req
        .bufs
        .c
        .first()
        .or(req.bufs.b.first())
        .copied()
        .ok_or_else(|| format!("{} cmd {}: no output buffer", req.kind, req.cmd))?;
    mem.write(addr, &data[..data.len().min(size)]).map_err(|f| format!("out buffer fault {:#x}", f.0))
}

fn name_of(v: u64) -> String {
    let b = v.to_le_bytes();
    let n = b.iter().position(|&c| c == 0).unwrap_or(8);
    String::from_utf8_lossy(&b[..n]).into_owned()
}

fn generic() -> Reply {
    let mut r = Reply::ok();
    r.generic = true;
    r
}

pub fn dispatch(k: &mut Kernel, mem: &mut Memory, req: &Req) -> Result<Reply, String> {
    if let Some(r) = crate::hle::dispatch(k, mem, req)? {
        return Ok(r);
    }
    let kind = req.kind;
    Ok(match (kind, req.cmd) {
        // ---- sm: (service manager) ----
        ("sm:", 0) => Reply::ok(),
        ("sm:", 1) => {
            let name = name_of(req.u64_at(0));
            if k.ipc_log {
                eprintln!("[sm] GetService(\"{name}\")");
            }
            Reply::ok().obj(&name)
        }
        ("sm:", 2) | ("sm:", 3) | ("sm:", 4) => Reply::ok(),

        // ---- set:sys ----
        ("set:sys", 3) | ("set:sys", 4) => {
            // GetFirmwareVersion(2): report 9.0.0
            let mut fw = vec![0u8; 0x100];
            fw[0] = 9;
            fw[1] = 0;
            fw[2] = 0;
            fw[4] = 9;
            fw[8..10].copy_from_slice(b"NX");
            fw[0x68..0x6D].copy_from_slice(b"9.0.0");
            fw[0x80..0x8E].copy_from_slice(b"NintendoSDK 9 ");
            write_out(mem, req, &fw)?;
            Reply::ok()
        }

        // ---- applet: application proxy tree ----
        ("appletOE", 0) => Reply::ok().obj("IApplicationProxy"),
        ("IApplicationProxy", 0) => Reply::ok().obj("ICommonStateGetter"),
        ("IApplicationProxy", 1) => Reply::ok().obj("ISelfController"),
        ("IApplicationProxy", 2) => Reply::ok().obj("IWindowController"),
        ("IApplicationProxy", 3) => Reply::ok().obj("IAudioController"),
        ("IApplicationProxy", 4) => Reply::ok().obj("IDisplayController"),
        ("IApplicationProxy", 10) => Reply::ok().obj("IProcessWindingController"),
        ("IApplicationProxy", 11) => Reply::ok().obj("ILibraryAppletCreator"),
        ("IApplicationProxy", 20) => Reply::ok().obj("IApplicationFunctions"),
        ("IApplicationProxy", 1000) => Reply::ok().obj("IDebugFunctions"),
        ("ICommonStateGetter", 0) => {
            // GetEventHandle: message-available event (signaled once for the initial focus message)
            let e = k.new_handle(Obj::Event(true));
            let mut r = Reply::ok();
            r.copy.push(e);
            r
        }
        ("ICommonStateGetter", 1) => {
            // ReceiveMessage: deliver FocusStateChanged (15) once, then "no message"
            static mut SENT: bool = false;
            // SAFETY: emulator is single-threaded on the host.
            unsafe {
                if !SENT {
                    SENT = true;
                    Reply::ok().data(&15u32.to_le_bytes())
                } else {
                    let mut r = Reply::ok();
                    r.result = 0x680; // AM: no message
                    r
                }
            }
        }
        ("ICommonStateGetter", 5) => Reply::ok().data(&[1u8]), // GetOperationMode: docked (1280x720)
        ("ICommonStateGetter", 6) => Reply::ok().data(&1u32.to_le_bytes()), // GetPerformanceMode
        ("ICommonStateGetter", 9) => Reply::ok().data(&[1u8]), // GetCurrentFocusState: InFocus
        ("IWindowController", 1) => Reply::ok().data(&0x10u64.to_le_bytes()), // GetAppletResourceUserId
        ("IWindowController", 10) => Reply::ok(), // AcquireForegroundRights
        (k2, c) if k2.starts_with("ISelfController") || k2 == "IApplicationFunctions" || k2 == "IAudioController"
            || k2 == "IDisplayController" || k2 == "IDebugFunctions" || k2 == "ILibraryAppletCreator" =>
        {
            let _ = c;
            Reply::ok().data(&[0u8; 0x10])
        }

        // ---- hid ----
        ("hid", 0) => Reply::ok().obj("IAppletResource"),
        ("IAppletResource", 0) => {
            let h = k.new_handle(Obj::SharedMem(0));
            let mut r = Reply::ok();
            r.copy.push(h);
            r
        }
        ("hid", _) => Reply::ok(),

        // ---- fs ----
        ("fsp-srv", 1) => Reply::ok(), // SetCurrentProcess
        ("fsp-srv", 18) => Reply::ok().obj("IFileSystem:sdmc"), // OpenSdCardFileSystem
        ("fsp-srv", 1003) => Reply::ok(), // DisableAutoSaveDataCreation
        ("fsp-srv", 200) => {
            // OpenDataStorageByCurrentProcess: the title's RomFS
            if k.romfs.is_some() { Reply::ok().obj("IStorage:romfs") } else { Reply::err(0x7D402) } // fs: path not found
        }
        ("fsp-srv", 202) | ("fsp-srv", 203) => Reply::ok().obj("IStorage"),
        ("IStorage:romfs", 0) => {
            // Read(offset, size) into the out buffer
            let (off, size) = (req.u64_at(0), req.u64_at(8) as usize);
            let (addr, cap) = out_buf(req).ok_or("IStorage::Read without an out buffer")?;
            let n = size.min(cap);
            let mut buf = vec![0u8; n];
            k.romfs.as_mut().unwrap().read(off, &mut buf)?;
            mem.write(addr, &buf).map_err(|f| format!("IStorage::Read write fault {:#x}", f.0))?;
            Reply::ok()
        }
        ("IStorage:romfs", 4) => Reply::ok().data(&k.romfs.as_ref().unwrap().size().to_le_bytes()),

        // ---- fs: sdmc mapped to a host folder ----
        ("IFileSystem:sdmc", c) => { let root = k.sdmc_root.clone(); fs_cmd(k, mem, req, c, &root)? }
        ("IFileSystem:save", c) => { let root = k.save_root(); fs_cmd(k, mem, req, c, &root)? }
        (f, c) if f.starts_with("IFile:") => file_cmd(mem, req, &f[6..], c)?,
        (d, c) if d.starts_with("IDirectory:") => dir_cmd(k, mem, req, &d[11..], c)?,

        // ---- nvdrv ----
        (n, 0) if n.starts_with("nvdrv") => {
            let path = read_in_str(mem, req)?;
            let fd = k.gfx.nv_open(&path);
            if k.ipc_log { eprintln!("[nv] open {path} -> fd {fd}"); }
            Reply::ok().data(&[fd.to_le_bytes(), 0u32.to_le_bytes()].concat())
        }
        (n, 1) if n.starts_with("nvdrv") => {
            let (fd, rq) = (req.u32_at(0), req.u32_at(4));
            let mut data = read_in_buf(mem, req)?;
            if std::env::var("NV_BT").ok().and_then(|v| u32::from_str_radix(&v, 16).ok()) == Some(rq & 0xFFFF) {
                let (mut fp, lr) = k.svc_frame;
                let mut bt = vec![lr];
                for _ in 0..16 {
                    let (Ok(nfp), Ok(lr)) = (mem.read_n(fp, 8), mem.read_n(fp + 8, 8)) else { break };
                    if fp == 0 { break; }
                    bt.push(lr);
                    fp = nfp;
                }
                eprintln!("[nv-bt] ioctl {rq:#x} lr chain {:x?}", bt);
            }
            let err = k.gfx.nv_ioctl(fd, rq, &mut data);
            if k.ipc_log { eprintln!("[nv] ioctl fd {fd} {rq:#010x}"); }
            if let Some((addr, size)) = out_buf(req) {
                let _ = mem.write(addr, &data[..data.len().min(size)]);
            }
            Reply::ok().data(&err.to_le_bytes())
        }
        (n, 11) if n.starts_with("nvdrv") => {
            // Ioctl2(fd, request): in buffer, extra in buffer, out buffer
            let (fd, rq) = (req.u32_at(0), req.u32_at(4));
            let mut data = read_auto_in(mem, req, 0)?;
            let extra = read_auto_in(mem, req, 1)?;
            let err = k.gfx.nv_ioctl2(mem, fd, rq, &mut data, &extra);
            if k.ipc_log { eprintln!("[nv] ioctl2 fd {fd} {rq:#010x} data {} extra {} bufs {:x?}", data.len(), extra.len(), req.bufs); }
            if let Some((addr, size)) = out_buf(req) {
                let _ = mem.write(addr, &data[..data.len().min(size)]);
            }
            Reply::ok().data(&err.to_le_bytes())
        }
        (n, 4) if n.starts_with("nvdrv") => {
            let e = k.new_handle(Obj::Event(true));
            let mut r = Reply::ok().data(&0u32.to_le_bytes());
            r.copy.push(e);
            r
        }
        (n, c) if n.starts_with("nvdrv") => {
            if k.ipc_log { eprintln!("[nv] nvdrv cmd {c}"); }
            Reply::ok().data(&0u32.to_le_bytes())
        }

        // ---- vi ----
        ("vi:m", 2) | ("vi:s", 1) | ("vi:u", 0) => Reply::ok().obj("IApplicationDisplayService"),
        ("IApplicationDisplayService", 100) => Reply::ok().obj("IHOSBinderDriverRelay"),
        ("IApplicationDisplayService", 101) => Reply::ok().obj("ISystemDisplayService"),
        ("IApplicationDisplayService", 102) => Reply::ok().obj("IManagerDisplayService"),
        ("IApplicationDisplayService", 103) => Reply::ok().obj("IHOSBinderDriverRelay"),
        ("IApplicationDisplayService", 1010) => Reply::ok().data(&1u64.to_le_bytes()),
        ("IApplicationDisplayService", 1102) => {
            Reply::ok().data(&[(crate::gfx::SCREEN_W as u64).to_le_bytes(), (crate::gfx::SCREEN_H as u64).to_le_bytes()].concat())
        }
        ("IApplicationDisplayService", 2020) => {
            let n = write_native_window(mem, req)?;
            Reply::ok().data(&n.to_le_bytes())
        }
        ("IApplicationDisplayService", 2030) | ("IManagerDisplayService", 2012) => {
            let n = write_native_window(mem, req)?;
            Reply::ok().data(&[1u64.to_le_bytes(), n.to_le_bytes()].concat())
        }
        ("IApplicationDisplayService", 5202) => {
            let mut r = Reply::ok();
            r.copy.push(k.vsync_event);
            r
        }
        ("IManagerDisplayService", 2010) => Reply::ok().data(&1u64.to_le_bytes()),
        ("IApplicationDisplayService", _) | ("IManagerDisplayService", _) | ("ISystemDisplayService", _) => {
            Reply::ok().data(&[0u8; 0x10])
        }
        ("IHOSBinderDriverRelay", 0) | ("IHOSBinderDriverRelay", 3) => {
            let code = req.u32_at(4);
            let parcel = read_in_buf(mem, req)?;
            let reply = k.gfx.transact(mem, code, &parcel);
            if k.ipc_log { eprintln!("[binder] code {code}"); }
            if let Some((addr, size)) = out_buf(req) {
                let _ = mem.write(addr, &reply[..reply.len().min(size)]);
            }
            Reply::ok()
        }
        ("IHOSBinderDriverRelay", 2) => {
            let e = k.new_handle(Obj::Event(true));
            let mut r = Reply::ok();
            r.copy.push(e);
            r
        }
        ("IHOSBinderDriverRelay", _) => Reply::ok(),

        _ => generic(),
    })
}

// First non-empty input buffer (X or A).
fn in_buf(req: &Req) -> Option<(u64, usize)> {
    req.bufs.x.iter().chain(req.bufs.a.iter()).find(|b| b.1 > 0).copied()
}
pub(crate) fn out_buf(req: &Req) -> Option<(u64, usize)> {
    req.bufs.c.iter().chain(req.bufs.b.iter()).find(|b| b.1 > 0).copied()
}
/// The k-th "auto select" input buffer: sent as both an X (pointer) and an A (map) descriptor,
/// one of which is empty.
pub(crate) fn read_auto_in(mem: &mut Memory, req: &Req, k: usize) -> Result<Vec<u8>, String> {
    let x = req.bufs.x.get(k).copied().filter(|b| b.1 > 0);
    let a = req.bufs.a.get(k).copied().filter(|b| b.1 > 0);
    let Some((addr, size)) = x.or(a) else { return Ok(Vec::new()) };
    let mut v = vec![0u8; size];
    mem.read(addr, &mut v).map_err(|f| format!("{} cmd {}: in buffer fault {:#x}", req.kind, req.cmd, f.0))?;
    Ok(v)
}

pub(crate) fn read_in_buf(mem: &mut Memory, req: &Req) -> Result<Vec<u8>, String> {
    let Some((addr, size)) = in_buf(req) else { return Ok(Vec::new()) };
    let mut v = vec![0u8; size];
    mem.read(addr, &mut v).map_err(|f| format!("{} cmd {}: in buffer fault {:#x}", req.kind, req.cmd, f.0))?;
    Ok(v)
}
fn read_in_str(mem: &mut Memory, req: &Req) -> Result<String, String> {
    let v = read_in_buf(mem, req)?;
    let n = v.iter().position(|&c| c == 0).unwrap_or(v.len());
    Ok(String::from_utf8_lossy(&v[..n]).into_owned())
}

fn write_native_window(mem: &mut Memory, req: &Req) -> Result<u64, String> {
    // Parcel: header + payload {type 2, pid 0, binder id, ..., "dispdrv"}
    let mut payload = vec![0u8; 0x28];
    payload[0..4].copy_from_slice(&2u32.to_le_bytes());
    payload[8..12].copy_from_slice(&crate::gfx::BINDER_ID.to_le_bytes());
    payload[0x18..0x1F].copy_from_slice(b"dispdrv");
    let mut p = Vec::new();
    for w in [payload.len() as u32, 0x10, 0, 0x10 + payload.len() as u32] {
        p.extend(w.to_le_bytes());
    }
    p.extend(payload);
    if let Some((addr, size)) = out_buf(req) {
        mem.write(addr, &p[..p.len().min(size)]).map_err(|f| format!("native window write fault {:#x}", f.0))?;
    }
    Ok(p.len() as u64)
}

// ---- filesystem ----
const FS_NOT_FOUND: u32 = 0x202;
const FS_EXISTS: u32 = 0x402;

fn host_path(root: &std::path::Path, alias: &Option<(std::path::PathBuf, std::path::PathBuf)>, mem: &mut Memory, req: &Req, which: usize) -> Result<std::path::PathBuf, String> {
    let (addr, size) = req.bufs.x.get(which).copied().ok_or("fs: missing path buffer")?;
    let mut v = vec![0u8; size.min(0x301)];
    mem.read(addr, &mut v).map_err(|f| format!("fs path fault {:#x}", f.0))?;
    let n = v.iter().position(|&c| c == 0).unwrap_or(v.len());
    let s = String::from_utf8_lossy(&v[..n]).into_owned();
    let rel: std::path::PathBuf = s.split('/').filter(|c| !c.is_empty() && *c != "." && *c != "..").collect();
    let p = root.join(rel);
    if let Some((from, to)) = alias {
        if &p == from && !p.exists() { return Ok(to.clone()); }
    }
    Ok(p)
}

fn err(code: u32) -> Reply {
    let mut r = Reply::ok();
    r.result = code;
    r
}

fn fs_cmd(k: &mut Kernel, mem: &mut Memory, req: &Req, c: u32, root: &std::path::Path) -> Result<Reply, String> {
    use std::fs;
    // a real SD card always has /switch (homebrew create their folders inside it)
    if root == k.sdmc_root.as_path() { let _ = fs::create_dir_all(root.join("switch")); }
    let alias = k.path_alias.clone().map(|(rel, host)| (root.join(rel), host));
    let p = || host_path(root, &alias, mem, req, 0);
    let mut p = p;
    Ok(match c {
        0 => {
            let path = p()?;
            if path.exists() { return Ok(err(FS_EXISTS)); }
            let f = fs::File::create(&path).map_err(|e| e.to_string());
            match f { Ok(f) => { let _ = f.set_len(req.u64_at(8)); Reply::ok() } Err(_) => err(FS_NOT_FOUND) }
        }
        1 => if fs::remove_file(p()?).is_ok() { Reply::ok() } else { err(FS_NOT_FOUND) },
        2 => {
            let path = p()?;
            if path.exists() { err(FS_EXISTS) } else if fs::create_dir(&path).is_ok() { Reply::ok() } else { err(FS_NOT_FOUND) }
        }
        3 => if fs::remove_dir(p()?).is_ok() { Reply::ok() } else { err(FS_NOT_FOUND) },
        4 => if fs::remove_dir_all(p()?).is_ok() { Reply::ok() } else { err(FS_NOT_FOUND) },
        5 | 6 => {
            let a = host_path(root, &alias, mem, req, 0)?;
            let b = host_path(root, &alias, mem, req, 1)?;
            if fs::rename(a, b).is_ok() { Reply::ok() } else { err(FS_NOT_FOUND) }
        }
        7 => {
            let path = p()?;
            match fs::metadata(&path) {
                Ok(m) => Reply::ok().data(&(if m.is_dir() { 0u32 } else { 1u32 }).to_le_bytes()),
                Err(_) => err(FS_NOT_FOUND),
            }
        }
        8 => {
            let path = p()?;
            if !path.is_file() { return Ok(err(FS_NOT_FOUND)); }
            Reply::ok().obj(&format!("IFile:{}", path.display()))
        }
        9 => {
            let path = p()?;
            if !path.is_dir() { return Ok(err(FS_NOT_FOUND)); }
            Reply::ok().obj(&format!("IDirectory:{}", path.display()))
        }
        10 => Reply::ok(),
        11 | 12 => Reply::ok().data(&(32u64 << 30).to_le_bytes()),
        14 => {
            // GetFileTimeStampRaw: created, modified, accessed (POSIX seconds), is_local_time
            let path = p()?;
            let Ok(m) = fs::metadata(&path) else { return Ok(err(FS_NOT_FOUND)) };
            let secs = |t: std::io::Result<std::time::SystemTime>| t.ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            let mut d = [0u8; 0x20];
            d[0..8].copy_from_slice(&secs(m.created()).to_le_bytes());
            d[8..16].copy_from_slice(&secs(m.modified()).to_le_bytes());
            d[16..24].copy_from_slice(&secs(m.accessed()).to_le_bytes());
            d[24] = 1;
            Reply::ok().data(&d)
        }
        _ => generic(),
    })
}

fn file_cmd(mem: &mut Memory, req: &Req, path: &str, c: u32) -> Result<Reply, String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let open_rw = || std::fs::OpenOptions::new().read(true).write(true).open(path);
    Ok(match c {
        0 => {
            let (off, size) = (req.u64_at(8), req.u64_at(16) as usize);
            let (addr, bsize) = out_buf(req).unwrap_or((0, 0));
            let mut f = crate::nca::open_file(std::path::Path::new(&path)).map_err(|e| format!("open {path}: {e}"))?;
            f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; size.min(bsize)];
            let mut n = 0;
            while n < buf.len() {
                match f.read(&mut buf[n..]) { Ok(0) => break, Ok(k) => n += k, Err(e) => return Err(e.to_string()) }
            }
            mem.write(addr, &buf[..n]).map_err(|f| format!("file read out fault {:#x}", f.0))?;
            Reply::ok().data(&(n as u64).to_le_bytes())
        }
        1 => {
            let (off, size) = (req.u64_at(8), req.u64_at(16) as usize);
            let (addr, bsize) = in_buf(req).unwrap_or((0, 0));
            let mut buf = vec![0u8; size.min(bsize)];
            mem.read(addr, &mut buf).map_err(|f| format!("file write in fault {:#x}", f.0))?;
            let mut f = open_rw().map_err(|e| format!("open {path}: {e}"))?;
            f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            f.write_all(&buf).map_err(|e| e.to_string())?;
            Reply::ok()
        }
        2 => Reply::ok(),
        3 => {
            open_rw().and_then(|f| f.set_len(req.u64_at(0))).map_err(|e| e.to_string())?;
            Reply::ok()
        }
        4 => {
            let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            Reply::ok().data(&len.to_le_bytes())
        }
        _ => generic(),
    })
}

fn dir_entries(path: &str) -> Vec<(String, bool, u64)> {
    let mut v: Vec<_> = std::fs::read_dir(path)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| {
                    let m = e.metadata().ok();
                    (e.file_name().to_string_lossy().into_owned(), m.as_ref().map_or(false, |m| m.is_dir()), m.map_or(0, |m| m.len()))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn dir_cmd(k: &mut Kernel, mem: &mut Memory, req: &Req, path: &str, c: u32) -> Result<Reply, String> {
    let entries = dir_entries(path);
    Ok(match c {
        0 => {
            let pos = k.dir_pos.entry(req.obj).or_insert(0);
            let (addr, size) = out_buf(req).unwrap_or((0, 0));
            let max = size / 0x310;
            let mut n = 0;
            while n < max && *pos < entries.len() {
                let (name, is_dir, len) = &entries[*pos];
                let mut e = vec![0u8; 0x310];
                let nb = name.as_bytes();
                e[..nb.len().min(0x300)].copy_from_slice(&nb[..nb.len().min(0x300)]);
                e[0x304] = if *is_dir { 0 } else { 1 };
                e[0x308..0x310].copy_from_slice(&len.to_le_bytes());
                mem.write(addr + (n * 0x310) as u64, &e).map_err(|f| format!("dir read fault {:#x}", f.0))?;
                n += 1;
                *pos += 1;
            }
            Reply::ok().data(&(n as u64).to_le_bytes())
        }
        1 => Reply::ok().data(&(entries.len() as u64).to_le_bytes()),
        _ => generic(),
    })
}
