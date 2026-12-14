//! High-level emulation of the system services retail games touch while starting up:
//! account, time, settings, applet (launch parameters, storages), apm, nifm, aoc, pctl, friends,
//! psm, csrng, save data. Returns None for anything not handled here.

use crate::ipc::{Reply, Req};
use crate::kernel::{Kernel, Obj};
use crate::mem::Memory;
use crate::services::{out_buf, read_in_buf};

/// The single emulated user.
pub const USER_ID: [u8; 16] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0xFE, 0xDC, 0xBA, 0x98, 0x76, 0x54, 0x32, 0x10];
pub const NICKNAME: &str = "Player";
const LANGS: [&str; 18] = ["ja", "en-US", "fr", "de", "it", "es", "zh-CN", "ko", "nl", "pt", "ru", "zh-TW", "en-GB", "fr-CA", "es-419", "zh-Hans", "zh-Hant", "pt-BR"];

const AM_NO_DATA: u32 = 0x480; // AM: no data in channel
const NIFM_NOT_CONNECTED: u32 = (300 << 9) | 110;

fn lang_code(s: &str) -> u64 {
    let mut b = [0u8; 8];
    b[..s.len()].copy_from_slice(s.as_bytes());
    u64::from_le_bytes(b)
}

fn event(k: &mut Kernel, signaled: bool) -> Reply {
    let e = k.new_handle(Obj::Event(signaled));
    let mut r = Reply::ok();
    r.copy.push(e);
    r
}

fn write_out(mem: &mut Memory, req: &Req, d: &[u8]) -> Result<(), String> {
    if let Some((addr, size)) = out_buf(req) {
        mem.write(addr, &d[..d.len().min(size)]).map_err(|f| format!("out buffer fault {:#x}", f.0))?;
    }
    Ok(())
}

fn auto_out_cap(req: &Req) -> usize {
    req.bufs.b.iter().chain(req.bufs.c.iter()).map(|b| b.1).max().unwrap_or(0)
}

fn write_auto_out(mem: &mut Memory, req: &Req, d: &[u8]) -> Result<(), String> {
    if let Some((addr, size)) = req.bufs.b.iter().chain(req.bufs.c.iter()).find(|b| b.1 > 0).copied() {
        mem.write(addr, &d[..d.len().min(size)]).map_err(|f| format!("auto out buffer fault {:#x}", f.0))?;
    }
    Ok(())
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn guest_secs(k: &Kernel) -> i64 {
    (k.ticks / crate::kernel::TICK_HZ) as i64
}

/// Days since 1970-01-01 -> (year, month 1-12, day 1-31)  (H. Hinnant's civil_from_days)
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// CalendarTime (8 bytes) + CalendarAdditionalInfo (0x18 bytes), UTC.
fn calendar(t: i64) -> Vec<u8> {
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400);
    let (y, m, d) = civil(days);
    let mut o = Vec::with_capacity(0x20);
    o.extend((y as u16).to_le_bytes());
    o.extend([m as u8, d as u8, (secs / 3600) as u8, (secs / 60 % 60) as u8, (secs % 60) as u8, 0]);
    let wday = (days + 4).rem_euclid(7) as u32;
    let yday = (days - days_from_civil(y, 1, 1)) as u32;
    o.extend(wday.to_le_bytes());
    o.extend(yday.to_le_bytes());
    o.extend(*b"UTC\0\0\0\0\0");
    o.extend(0u32.to_le_bytes()); // is DST
    o.extend(0i32.to_le_bytes()); // UTC offset
    o
}

/// Fills the time service's shared memory (read lock-free by the SDK / libnx).
pub fn write_time_shmem(k: &Kernel, mem: &mut Memory, base: u64) {
    let off = unix_now() - guest_secs(k);
    let mut ctx = vec![0u8; 0x20];
    ctx[0..8].copy_from_slice(&off.to_le_bytes());
    // steady clock context (internal offset 0, source id 0) at 0x00; user/local clock at 0x38; network at 0x80
    let _ = mem.write(base, &[0u8; 0x38]);
    for o in [0x38u64, 0x80] {
        let _ = mem.write(base + o, &0u32.to_le_bytes());
        let _ = mem.write(base + o + 8, &ctx);
        let _ = mem.write(base + o + 8 + 0x20, &ctx);
    }
    let _ = mem.write(base + 0xC8, &[0u8; 0x10]);
}

fn uid_list(mem: &mut Memory, req: &Req) -> Result<Reply, String> {
    let mut d = vec![0u8; 0x10 * 8];
    d[..16].copy_from_slice(&USER_ID);
    write_out(mem, req, &d)?;
    Ok(Reply::ok())
}

fn profile_base() -> Vec<u8> {
    let mut b = vec![0u8; 0x38];
    b[..16].copy_from_slice(&USER_ID);
    b[16..24].copy_from_slice(&1_700_000_000u64.to_le_bytes());
    b[24..24 + NICKNAME.len()].copy_from_slice(NICKNAME.as_bytes());
    b
}

fn new_storage(k: &mut Kernel, data: Vec<u8>) -> String {
    let id = k.am_storages.len() as u32;
    k.am_storages.push(data);
    format!("AmStorage:{id}")
}

fn offline() -> bool { std::env::var_os("SWITCHEMU_OFFLINE").is_some() }

pub fn dispatch(k: &mut Kernel, mem: &mut Memory, req: &Req) -> Result<Option<Reply>, String> {
    let kind = match req.kind {
        "acc:u0" | "acc:u1" | "acc:su" | "acc:aa" => "acc",
        "time:u" | "time:a" | "time:s" | "time:r" | "time:p" => "time",
        "apm" | "apm:p" | "apm:am" => "apm",
        "nifm:u" | "nifm:a" | "nifm:s" => "nifm",
        "aoc:u" => "aoc",
        "pctl" | "pctl:a" | "pctl:s" | "pctl:r" => "pctl",
        "friends:u" | "friends:v" | "friends:m" | "friends:s" | "friends:a" => "friends",
        "spl:" | "spl:mig" | "spl:fs" | "spl:ssl" | "spl:es" | "spl:manu" => "spl",
        "fatal:u" => "fatal",
        "bsd:u" | "bsd:s" | "bsd:a" => "bsd",
        k => k,
    };
    let r = match (kind, req.cmd) {
        // ---------------- applet ----------------
        ("IApplicationFunctions", 1) => {
            // PopLaunchParameter(kind): 2 = preselected user
            if req.u32_at(0) == 2 {
                let mut d = vec![0u8; 0x88];
                d[0..4].copy_from_slice(&0xC79497CAu32.to_le_bytes());
                d[4] = 1;
                d[8..24].copy_from_slice(&USER_ID);
                let s = new_storage(k, d);
                Reply::ok().obj(&s)
            } else {
                Reply::err(AM_NO_DATA)
            }
        }
        ("IApplicationFunctions", 20) => Reply::ok().data(&0u64.to_le_bytes()), // EnsureSaveData
        ("IApplicationFunctions", 21) => Reply::ok().data(&lang_code("en-US").to_le_bytes()), // GetDesiredLanguage
        ("IApplicationFunctions", 23) => {
            let mut v = [0u8; 0x10];
            v[..5].copy_from_slice(b"1.0.0");
            Reply::ok().data(&v)
        }
        ("IApplicationFunctions", 40) => Reply::ok().data(&[0u8; 8]), // NotifyRunning
        ("IApplicationFunctions", 50) => Reply::ok().data(&[0x42u8; 16]), // GetPseudoDeviceId
        ("IApplicationFunctions", 123) => Reply::ok().data(&(-1i32).to_le_bytes()), // GetPreviousProgramIndex
        ("IApplicationFunctions", 130) | ("IApplicationFunctions", 140) | ("IApplicationFunctions", 150) | ("IApplicationFunctions", 160) => event(k, false),
        ("IApplicationFunctions", 141) | ("IApplicationFunctions", 151) => Reply::err(AM_NO_DATA),
        ("ISelfController", 9) | ("ISelfController", 90) => event(k, false),
        ("ISelfController", 40) => Reply::ok().data(&1u64.to_le_bytes()), // CreateManagedDisplayLayer
        ("ISelfController", 44) => Reply::ok().data(&[1u64.to_le_bytes(), 2u64.to_le_bytes()].concat()),
        ("ISelfController", 61) => Reply::ok().data(&0u64.to_le_bytes()),
        ("ICommonStateGetter", 50) => Reply::ok().data(&[0u8; 8]),
        ("ICommonStateGetter", 60) => Reply::ok().data(&[1280u32.to_le_bytes(), 720u32.to_le_bytes()].concat()),
        ("ICommonStateGetter", 61) => event(k, false),
        ("ICommonStateGetter", 300) => Reply::ok().data(&[1u8, 0, 0, 0]),
        ("IAudioController", 1) | ("IAudioController", 2) => Reply::ok().data(&1.0f32.to_le_bytes()),
        ("ILibraryAppletCreator", 10) | ("ILibraryAppletCreator", 11) => {
            // CreateStorage(size) / CreateTransferMemoryStorage
            let size = (req.u64_at(if req.cmd == 11 { 8 } else { 0 }) as usize).min(64 << 20);
            let s = new_storage(k, vec![0u8; size]);
            Reply::ok().obj(&s)
        }
        (s, 0) if s.starts_with("AmStorage:") => Reply::ok().obj(&format!("AmStorageAccessor:{}", &s[10..])),
        (s, c) if s.starts_with("AmStorageAccessor:") => {
            let id: usize = s[18..].parse().map_err(|_| "bad storage id")?;
            let len = k.am_storages[id].len();
            match c {
                0 => Reply::ok().data(&(len as u64).to_le_bytes()),
                10 => {
                    let off = req.u64_at(0) as usize;
                    let d = read_in_buf(mem, req)?;
                    let end = (off + d.len()).min(len);
                    if off < end { k.am_storages[id][off..end].copy_from_slice(&d[..end - off]); }
                    Reply::ok()
                }
                11 => {
                    let off = (req.u64_at(0) as usize).min(len);
                    let d = k.am_storages[id][off..].to_vec();
                    write_out(mem, req, &d)?;
                    Reply::ok()
                }
                _ => Reply::ok(),
            }
        }

        // ---------------- account ----------------
        ("acc", 0) => Reply::ok().data(&1i32.to_le_bytes()), // GetUserCount
        ("acc", 1) => Reply::ok().data(&[1u8, 0, 0, 0]),       // GetUserExistence
        ("acc", 2) | ("acc", 3) | ("acc", 141) | ("acc", 60) | ("acc", 131) => uid_list(mem, req)?,
        ("acc", 4) | ("acc", 51) => Reply::ok().data(&USER_ID), // GetLastOpenedUser / TrySelectUserWithoutInteraction
        ("acc", 5) => Reply::ok().obj("IProfile"),
        ("acc", 50) | ("acc", 150) => Reply::ok().data(&[0u8; 8]),
        ("acc", 100) | ("acc", 140) | ("acc", 110) | ("acc", 111) => Reply::ok(), // InitializeApplicationInfo, thumbnails
        ("acc", 101) => Reply::ok().obj("IManagerForApplication"),
        ("acc", 102) => Reply::ok().obj("IAsyncContext"),
        ("IProfile", 0) => {
            let mut ud = vec![0u8; 0x80];
            ud[4] = 1; // icon id
            write_out(mem, req, &ud)?;
            Reply::ok().data(&profile_base())
        }
        ("IProfile", 1) => Reply::ok().data(&profile_base()),
        ("IProfile", 10) => Reply::ok().data(&0u32.to_le_bytes()),
        ("IProfile", 11) => Reply::ok().data(&0u32.to_le_bytes()),
        ("IManagerForApplication", 1) => Reply::ok().data(&0x0123_4567_89AB_CDEFu64.to_le_bytes()),
        ("IManagerForApplication", 2) => Reply::ok().obj("IAsyncContext"),
        ("IAsyncContext", 0) => event(k, true),
        ("IAsyncContext", 2) => Reply::ok().data(&[1u8, 0, 0, 0]), // HasDone

        // ---------------- time ----------------
        ("time", 0) | ("time", 4) => Reply::ok().obj("ISystemClock"),
        ("time", 1) | ("time", 5) => Reply::ok().obj("ISystemClock"),
        ("time", 2) => Reply::ok().obj("ISteadyClock"),
        ("time", 3) => Reply::ok().obj("ITimeZoneService"),
        ("time", 20) => {
            let h = k.new_handle(Obj::SharedMem(1));
            let mut r = Reply::ok();
            r.copy.push(h);
            r
        }
        ("time", 100) => Reply::ok().data(&[1u8, 0, 0, 0]),
        ("ISystemClock", 0) => Reply::ok().data(&unix_now().to_le_bytes()),
        ("ISystemClock", 2) => {
            let mut c = vec![0u8; 0x20];
            c[0..8].copy_from_slice(&(unix_now() - guest_secs(k)).to_le_bytes());
            Reply::ok().data(&c)
        }
        ("ISystemClock", 4) => event(k, false),
        ("ISteadyClock", 0) => {
            let mut t = vec![0u8; 0x18];
            t[0..8].copy_from_slice(&guest_secs(k).to_le_bytes());
            Reply::ok().data(&t)
        }
        ("ISteadyClock", _) => Reply::ok().data(&0u64.to_le_bytes()),
        ("ITimeZoneService", 0) => {
            let mut n = [0u8; 0x24];
            n[..3].copy_from_slice(b"UTC");
            Reply::ok().data(&n)
        }
        ("ITimeZoneService", 2) => Reply::ok().data(&1u32.to_le_bytes()),
        ("ITimeZoneService", 3) => {
            let mut n = [0u8; 0x24];
            n[..3].copy_from_slice(b"UTC");
            write_out(mem, req, &n)?;
            Reply::ok().data(&1u32.to_le_bytes())
        }
        ("ITimeZoneService", 5) => Reply::ok().data(&[0u8; 0x10]),
        ("ITimeZoneService", 100) | ("ITimeZoneService", 101) => Reply::ok().data(&calendar(req.u64_at(0) as i64)),
        ("ITimeZoneService", 201) | ("ITimeZoneService", 202) => {
            // ToPosixTime(CalendarTime): one result
            let p = &req.params;
            let y = u16::from_le_bytes([p[0], p[1]]) as i64;
            let t = days_from_civil(y, p[2] as u32, p[3] as u32) * 86400 + p[4] as i64 * 3600 + p[5] as i64 * 60 + p[6] as i64;
            write_out(mem, req, &t.to_le_bytes())?;
            Reply::ok().data(&1u32.to_le_bytes())
        }

        // ---------------- settings ----------------
        ("set", 0) => Reply::ok().data(&lang_code("en-US").to_le_bytes()),
        ("set", 1) | ("set", 5) => {
            let d: Vec<u8> = LANGS.iter().flat_map(|l| lang_code(l).to_le_bytes()).collect();
            let n = out_buf(req).map_or(0, |b| b.1 / 8).min(LANGS.len());
            write_out(mem, req, &d[..n * 8])?;
            Reply::ok().data(&(n as u32).to_le_bytes())
        }
        ("set", 3) | ("set", 6) => Reply::ok().data(&(LANGS.len() as u32).to_le_bytes()),
        ("set", 4) => Reply::ok().data(&1u32.to_le_bytes()), // region: USA
        ("set", 8) => Reply::ok().data(&[0u8; 8]), // GetQuestFlag
        ("set", 9) => Reply::ok().data(&[0u8; 8]), // GetKeyCodeMap

        // ---------------- apm ----------------
        ("apm", 0) => Reply::ok().obj("IApmSession"),
        ("apm", 1) => Reply::ok().data(&0u32.to_le_bytes()),
        ("IApmSession", 1) => Reply::ok().data(&0x0001_0000u32.to_le_bytes()),

        // ---------------- nifm: connected over "ethernet" unless SWITCHEMU_OFFLINE is set ----------------
        ("nifm", 4) | ("nifm", 5) => Reply::ok().obj("INifmGeneral"),
        ("INifmGeneral", 4) => Reply::ok().obj("INifmRequest"),
        ("INifmGeneral", 1) => { write_out(mem, req, &[0u8; 4])?; Reply::ok() }
        _ if kind.starts_with("INifm") && offline() && matches!((kind, req.cmd), ("INifmGeneral", 12 | 18 | 5) | ("INifmRequest", 1)) => Reply::err(NIFM_NOT_CONNECTED),
        ("INifmGeneral", 12) => Reply::ok().data(&[10, 0, 0, 2]), // GetCurrentIpAddress
        ("INifmGeneral", 18) => Reply::ok().data(&[2, 3, 4, 0]), // type ethernet, strength 3, status connected
        ("INifmGeneral", 5) => { write_out(mem, req, &[0u8; 0x17C])?; Reply::ok() }
        ("INifmGeneral", 21) | ("INifmGeneral", 22) => Reply::ok().data(&[(!offline()) as u8, 0, 0, 0, 0, 0, 0, 0]),
        ("INifmRequest", 0) => Reply::ok().data(&(if offline() { 1u32 } else { 3 }).to_le_bytes()),
        ("INifmRequest", 1) => Reply::ok(),
        ("INifmRequest", 2) => {
            let (a, b) = (k.new_handle(Obj::Event(true)), k.new_handle(Obj::Event(true)));
            let mut r = Reply::ok();
            r.copy.push(a);
            r.copy.push(b);
            r
        }

        // ---------------- ssl: TLS on the host over the guest's socket ----------------
        ("ssl", 0) => Reply::ok().obj("ISslContext"),
        ("ssl", _) => Reply::ok().data(&[0u8; 8]),
        ("ISslContext", 2) => { let id = k.ssl.new_conn(); Reply::ok().obj(&format!("ISslConnection:{id}")) }
        ("ISslContext", 4) | ("ISslContext", 5) | ("ISslContext", 8) | ("ISslContext", 9) => Reply::ok().data(&1u64.to_le_bytes()),
        ("ISslContext", _) => Reply::ok().data(&[0u8; 8]),
        (o, c) if o.starts_with("ISslConnection:") => {
            let id: u32 = o[15..].parse().unwrap_or(0);
            let tr = std::env::var_os("NET_TRACE").is_some();
            let res = |r: Result<u32, u32>| match r { Ok(v) => Reply::ok().data(&v.to_le_bytes()), Err(e) => Reply::err(e) };
            let r = match c {
                0 => { let fd = req.u32_at(0) as i32; if let Some(x) = k.ssl.conns.get_mut(&id) { x.fd = fd; } Reply::ok().data(&fd.to_le_bytes()) }
                1 => {
                    let v = req.bufs.a.first().map(|&(a, n)| { let mut v = vec![0u8; n]; let _ = mem.read(a, &mut v); v }).unwrap_or_default();
                    let host = String::from_utf8_lossy(&v[..v.iter().position(|&b| b == 0).unwrap_or(v.len())]).into_owned();
                    if let Some(x) = k.ssl.conns.get_mut(&id) { x.host = host; }
                    Reply::ok()
                }
                2 => { if let Some(x) = k.ssl.conns.get_mut(&id) { x.verify = req.u32_at(0); } Reply::ok() }
                3 => { if let Some(x) = k.ssl.conns.get_mut(&id) { x.io_mode = req.u32_at(0); } Reply::ok() }
                4 => Reply::ok().data(&k.ssl.conns.get(&id).map(|x| x.fd).unwrap_or(-1).to_le_bytes()),
                6 => Reply::ok().data(&k.ssl.conns.get(&id).map(|x| x.verify).unwrap_or(0).to_le_bytes()),
                7 => Reply::ok().data(&k.ssl.conns.get(&id).map(|x| x.io_mode).unwrap_or(1).to_le_bytes()),
                8 => res(k.ssl.handshake(id, &k.net).map(|_| 0)),
                9 => match k.ssl.handshake(id, &k.net) { Ok(()) => Reply::ok().data(&[0u8; 8]), Err(e) => Reply::err(e) },
                10 => {
                    let Some(&(addr, cap)) = req.bufs.b.iter().find(|b| b.1 > 0) else { return Ok(Some(Reply::ok().data(&0u32.to_le_bytes()))) };
                    match k.ssl.read(id, cap) {
                        Ok(d) => { mem.write(addr, &d).map_err(|f| format!("ssl read fault {:#x}", f.0))?; res(Ok(d.len() as u32)) }
                        Err(e) => res(Err(e)),
                    }
                }
                11 => {
                    let v = req.bufs.a.first().map(|&(a, n)| { let mut v = vec![0u8; n]; let _ = mem.read(a, &mut v); v }).unwrap_or_default();
                    res(k.ssl.write(id, &v).map(|n| n as u32))
                }
                12 => res(Ok(k.ssl.pending(id) as u32)),
                14 => res(Ok(k.ssl.poll(id, req.u32_at(0)))),
                16 => res(Ok(0)),
                _ => Reply::ok().data(&[0u8; 8]),
            };
            if tr && !matches!(c, 12 | 14) { eprintln!("[ssl] conn {id} cmd {c} -> {:#x}", r.result); }
            r
        }

        // ---------------- sfdnsres: resolve through the host ----------------
        ("sfdnsres", 6) | ("sfdnsres", 12) => {
            let rd = |mem: &mut Memory, i: usize| -> Vec<u8> {
                let Some(&(addr, size)) = req.bufs.a.get(i) else { return Vec::new() };
                let mut v = vec![0u8; size];
                let _ = mem.read(addr, &mut v);
                v
            };
            let cstr = |v: Vec<u8>| String::from_utf8_lossy(&v[..v.iter().position(|&b| b == 0).unwrap_or(v.len())]).into_owned();
            let host = cstr(rd(mem, 0));
            let port: u16 = cstr(rd(mem, 1)).parse().unwrap_or(0);
            let hints = rd(mem, 2);
            let be = |o: usize| hints.get(o..o + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).unwrap_or(0);
            let (socktype, proto) = if be(0) == 0xBEEFCAFE { (be(12), be(16)) } else { (1, 6) };
            let addrs = crate::net::resolve(&host);
            if std::env::var_os("NET_TRACE").is_some() { eprintln!("[dns] {host}:{port} -> {addrs:?}"); }
            let mut out = Vec::new();
            for ip in &addrs {
                for v in [0xBEEFCAFEu32, 0, 2, socktype.max(1), proto, 16] { out.extend_from_slice(&v.to_be_bytes()); }
                // libnx byte-swaps sin_port / sin_addr when deserializing (ntohs/ntohl)
                let mut sa = crate::net::sockaddr(std::net::SocketAddrV4::new(*ip, port));
                sa[2..4].reverse();
                sa[4..8].reverse();
                out.extend_from_slice(&sa);
                out.push(0); // no canonical name
            }
            out.extend_from_slice(&0u32.to_le_bytes());
            if let Some(&(addr, size)) = req.bufs.b.iter().find(|b| b.1 > 0) {
                mem.write(addr, &out[..out.len().min(size)]).map_err(|f| format!("sfdnsres out fault {:#x}", f.0))?;
            }
            // EAI_NONAME = 8 (newlib numbering), errno ENOENT-ish when nothing resolved
            let ret: i32 = if addrs.is_empty() { 8 } else { 0 };
            let mut d = Vec::new();
            if req.cmd == 6 {
                d.extend_from_slice(&ret.to_le_bytes());
                d.extend_from_slice(&0u32.to_le_bytes());
                d.extend_from_slice(&(out.len() as u32).to_le_bytes());
            } else {
                d.extend_from_slice(&(out.len() as u32).to_le_bytes());
                d.extend_from_slice(&ret.to_le_bytes());
                d.extend_from_slice(&0u32.to_le_bytes());
                d.extend_from_slice(&0u32.to_le_bytes());
            }
            Reply::ok().data(&d)
        }

        // ---------------- add-on content: none ----------------
        ("aoc", 0) | ("aoc", 1) | ("aoc", 2) | ("aoc", 3) => Reply::ok().data(&0u32.to_le_bytes()),
        ("aoc", 5) => Reply::ok().data(&(k.title_id + 0x1000).to_le_bytes()),
        ("aoc", 8) | ("aoc", 10) => event(k, false),
        ("aoc", 100) | ("aoc", 101) => Reply::ok().obj("IPurchaseEventManager"),
        ("IPurchaseEventManager", 2) => event(k, false),

        // ---------------- parental controls: unrestricted ----------------
        ("pctl", 0) | ("pctl", 1) => Reply::ok().obj("IParentalControlService"),
        ("IParentalControlService", 1432) | ("IParentalControlService", 1457) | ("IParentalControlService", 1471) => event(k, false),
        ("IParentalControlService", _) => Reply::ok().data(&[0u8; 8]),

        // ---------------- friends / notifications ----------------
        ("friends", 0) => Reply::ok().obj("IFriendService"),
        ("friends", 1) => Reply::ok().obj("INotificationService"),
        ("IFriendService", 0) | ("INotificationService", 0) => event(k, false),

        // ---------------- misc ----------------
        ("psm", 0) => Reply::ok().data(&100u32.to_le_bytes()),
        ("psm", 1) => Reply::ok().data(&1u32.to_le_bytes()),
        ("psm", 7) => Reply::ok().obj("IPsmSession"),
        ("IPsmSession", 0) => event(k, false),
        ("csrng", 0) | ("spl", 7) => {
            let n = out_buf(req).map_or(0, |b| b.1);
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (unix_now() as u64) ^ k.ticks;
            let d: Vec<u8> = (0..n).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x as u8 }).collect();
            write_out(mem, req, &d)?;
            Reply::ok()
        }
        ("lm", 0) => Reply::ok().obj("ILogger"),
        ("ILogger", 0) => {
            if k.ipc_log {
                if let Ok(d) = read_in_buf(mem, req) { eprintln!("[lm] {} bytes", d.len()); }
            }
            Reply::ok()
        }
        ("fatal", _) => return Err(format!("the game called fatal (cmd {}), result {:#x}", req.cmd, req.u64_at(0) as u32)),
        ("bsd", c) => {
            let tr = std::env::var_os("NET_TRACE").is_some();
            let ret = |r: (i32, u32)| {
                if tr { eprintln!("[bsd] cmd {c} fd {} -> {} errno {}", req.u32_at(0) as i32, r.0, r.1); }
                Reply::ok().data(&[r.0.to_le_bytes(), r.1.to_le_bytes()].concat())
            };
            let fd = req.u32_at(0) as i32;
            match c {
                0 => Reply::ok().data(&0u32.to_le_bytes()),
                1 => Reply::ok(),
                2 | 3 => ret(k.net.socket(req.u32_at(4))),
                5 => ret((0, 0)),
                6 => {
                    let n = req.u32_at(0) as usize;
                    let inp = crate::services::read_auto_in(mem, req, 0)?;
                    let mut out = inp.clone();
                    let mut ready = 0;
                    for i in 0..n.min(inp.len() / 8) {
                        let pfd = i32::from_le_bytes(inp[i * 8..i * 8 + 4].try_into().unwrap());
                        let ev = u16::from_le_bytes([inp[i * 8 + 4], inp[i * 8 + 5]]);
                        let r = if pfd < 0 { 0 } else { k.net.poll_one(pfd, ev) };
                        if tr { eprintln!("[bsd] poll fd {pfd} ev {ev:#x} -> {r:#x}"); }
                        if r != 0 { ready += 1; }
                        out[i * 8 + 6..i * 8 + 8].copy_from_slice(&r.to_le_bytes());
                    }
                    write_auto_out(mem, req, &out)?;
                    ret((ready, 0))
                }
                8 | 9 | 25 => {
                    let cap = auto_out_cap(req);
                    let (r, e, d) = k.net.recv(fd, cap);
                    write_auto_out(mem, req, &d)?;
                    ret((r, e))
                }
                10 | 11 | 24 => {
                    let d = crate::services::read_auto_in(mem, req, 0)?;
                    ret(k.net.send(fd, &d))
                }
                12 => ret((-1, crate::net::EAGAIN)),
                14 => {
                    let a = crate::services::read_auto_in(mem, req, 0)?;
                    if tr { eprintln!("[bsd] connect {:02x?} -> {:?}", &a[..a.len().min(16)], crate::net::parse_sockaddr(&a)); }
                    ret(k.net.connect(fd, crate::net::parse_sockaddr(&a)))
                }
                15 | 16 => {
                    let a = crate::net::sockaddr(std::net::SocketAddrV4::new(std::net::Ipv4Addr::new(127, 0, 0, 1), 0));
                    write_auto_out(mem, req, &a)?;
                    Reply::ok().data(&[0i32.to_le_bytes(), 0u32.to_le_bytes(), 16u32.to_le_bytes()].concat())
                }
                17 => {
                    write_auto_out(mem, req, &[0u8; 4])?;
                    Reply::ok().data(&[0i32.to_le_bytes(), 0u32.to_le_bytes(), 4u32.to_le_bytes()].concat())
                }
                20 => {
                    let (cmd, arg) = (req.u32_at(4), req.u32_at(8));
                    match cmd {
                        3 => ret((if k.net.is_nonblock(fd) { 4 } else { 0 }, 0)),
                        4 => { k.net.set_nonblock(fd, arg & 4 != 0); ret((0, 0)) }
                        _ => ret((0, 0)),
                    }
                }
                26 => ret(k.net.close(fd)),
                _ => ret((0, 0)),
            }
        }
        ("hid", 106) => event(k, false),            // AcquireNpadStyleSetUpdateEventHandle
        ("hid", 121) => Reply::ok().data(&1u64.to_le_bytes()), // GetNpadJoyHoldType
        ("hid", 200) => Reply::ok().data(&[1u32.to_le_bytes(), 0u32.to_le_bytes()].concat()),
        ("hid", 203) => Reply::ok().obj("IActiveVibrationDeviceList"),
        ("hid", 211) => Reply::ok().data(&[1u8, 0, 0, 0]),
        ("IActiveVibrationDeviceList", _) => Reply::ok(),

        // ---------------- audout ----------------
        ("audout:u", 0) | ("audout:u", 2) => {
            let mut n = [0u8; 0x100];
            n[..9].copy_from_slice(b"DeviceOut");
            write_out(mem, req, &n)?;
            Reply::ok().data(&1u32.to_le_bytes())
        }
        ("audout:u", 1) | ("audout:u", 3) => {
            let ch = match req.u32_at(4) & 0xFFFF { 1 => 1, _ => 2 };
            let ev = k.new_handle(Obj::Event(false));
            let id = k.audio.open(ch, ev);
            let mut n = [0u8; 0x100];
            n[..9].copy_from_slice(b"DeviceOut");
            write_out(mem, req, &n)?;
            let d = [crate::audio::RATE, ch, 2 /* PCM16 */, 1 /* stopped */];
            Reply::ok().data(&d.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>()).obj(&format!("IAudioOut:{id}"))
        }
        (o, c) if o.starts_with("IAudioOut:") => {
            let id: usize = o[10..].parse().map_err(|_| "bad audio out id")?;
            let out = &mut k.audio.outs[id];
            match c {
                0 => Reply::ok().data(&(if out.started { 0u32 } else { 1 }).to_le_bytes()),
                1 => { out.started = true; Reply::ok() }
                2 => { out.started = false; Reply::ok() }
                3 | 7 => {
                    let d = if c == 7 { crate::services::read_auto_in(mem, req, 0)? } else { read_in_buf(mem, req)? };
                    if d.len() >= 0x28 {
                        let q = |o: usize| u64::from_le_bytes(d[o..o + 8].try_into().unwrap());
                        let (ptr, size, off) = (q(8), q(0x18), q(0x20));
                        out.queue.push_back(crate::audio::OutBuf { tag: req.u64_at(0), ptr: ptr + off, size, pos: 0 });
                    }
                    Reply::ok()
                }
                4 => {
                    let mut r = Reply::ok();
                    r.copy.push(out.event);
                    r
                }
                5 | 8 => {
                    let cap = if c == 8 { req.bufs.c.iter().chain(req.bufs.b.iter()).map(|b| b.1).max().unwrap_or(0) } else { out_buf(req).map_or(0, |b| b.1) } / 8;
                    let n = cap.min(out.released.len());
                    let tags: Vec<u8> = out.released.drain(..n).flat_map(|t| t.to_le_bytes()).collect();
                    if let Some((addr, _)) = req.bufs.c.iter().chain(req.bufs.b.iter()).find(|b| b.1 > 0).copied() {
                        mem.write(addr, &tags).map_err(|f| format!("audout released fault {:#x}", f.0))?;
                    }
                    Reply::ok().data(&(n as u32).to_le_bytes())
                }
                6 => {
                    let tag = req.u64_at(0);
                    Reply::ok().data(&[out.queue.iter().any(|b| b.tag == tag) as u8, 0, 0, 0])
                }
                9 => Reply::ok().data(&(out.queue.len() as u32).to_le_bytes()),
                10 => Reply::ok().data(&out.played.to_le_bytes()),
                11 => Reply::ok().data(&[out.queue.is_empty() as u8, 0, 0, 0]),
                12 => { out.volume = f32::from_bits(req.u32_at(0)); Reply::ok() }
                13 => Reply::ok().data(&out.volume.to_le_bytes()),
                _ => Reply::ok(),
            }
        }

        // ---------------- audren ----------------
        ("audren:u", 0) | ("audren:u", 3) => {
            let p = &req.params;
            let rate = u32::from_le_bytes(p[0..4].try_into().unwrap());
            let voices = u32::from_le_bytes(p[16..20].try_into().unwrap()) as usize;
            let ev = k.new_handle(Obj::Event(false));
            k.audio.renderers.push(crate::audren::Renderer::new(ev, rate, voices));
            Reply::ok().obj(&format!("IAudioRenderer:{}", k.audio.renderers.len() - 1))
        }
        ("audren:u", 1) => {
            let voices = u32::from_le_bytes(req.params[16..20].try_into().unwrap()) as u64;
            let size = (0x40000 + voices * 0x800 + 0xFFF) & !0xFFF;
            Reply::ok().data(&size.to_le_bytes())
        }
        ("audren:u", 2) | ("audren:u", 4) => Reply::ok().obj("IAudioDevice"),
        (o, c) if o.starts_with("IAudioRenderer:") => {
            let id: usize = o[15..].parse().map_err(|_| "bad renderer id")?;
            match c {
                0 => Reply::ok().data(&k.audio.renderers[id].rate.to_le_bytes()),
                1 => Reply::ok().data(&240u32.to_le_bytes()),
                2 => Reply::ok().data(&24u32.to_le_bytes()),
                3 => Reply::ok().data(&(if k.audio.renderers[id].started { 0u32 } else { 1 }).to_le_bytes()),
                4 | 10 => {
                    let inp = if c == 10 { crate::services::read_auto_in(mem, req, 0)? } else { read_in_buf(mem, req)? };
                    let outs: Vec<(u64, usize)> = req.bufs.b.iter().chain(req.bufs.c.iter()).filter(|b| b.1 > 0).copied().collect();
                    let (addr, cap) = outs.first().copied().ok_or("RequestUpdate without an output buffer")?;
                    let o = k.audio.renderers[id].update(mem, &inp, cap)?;
                    mem.write(addr, &o[..o.len().min(cap)]).map_err(|f| format!("audren out fault {:#x}", f.0))?;
                    Reply::ok()
                }
                5 => { k.audio.renderers[id].started = true; Reply::ok() }
                6 => { k.audio.renderers[id].started = false; Reply::ok() }
                7 => {
                    let mut r = Reply::ok();
                    r.copy.push(k.audio.renderers[id].event);
                    r
                }
                9 => Reply::ok().data(&100u32.to_le_bytes()),
                _ => Reply::ok(),
            }
        }
        ("IAudioDevice", 0) | ("IAudioDevice", 6) => {
            let mut n = [0u8; 0x100];
            n[..12].copy_from_slice(b"MainAudioOut");
            write_out(mem, req, &n)?;
            Reply::ok().data(&1u32.to_le_bytes())
        }
        ("IAudioDevice", 2) | ("IAudioDevice", 8) => Reply::ok().data(&1.0f32.to_le_bytes()),
        ("IAudioDevice", 3) | ("IAudioDevice", 10) | ("IAudioDevice", 13) => {
            let mut n = [0u8; 0x100];
            n[..12].copy_from_slice(b"MainAudioOut");
            write_out(mem, req, &n)?;
            Reply::ok()
        }
        ("IAudioDevice", 4) | ("IAudioDevice", 11) | ("IAudioDevice", 12) => event(k, false),
        ("IAudioDevice", 5) => Reply::ok().data(&2u32.to_le_bytes()),
        ("IAudioDevice", _) => Reply::ok(),

        // ---------------- save data ----------------
        ("fsp-srv", 22) => Reply::ok(), // CreateSaveDataFileSystem
        ("fsp-srv", 51) | ("fsp-srv", 52) | ("fsp-srv", 53) => {
            let root = k.save_root();
            std::fs::create_dir_all(&root).map_err(|e| format!("save dir {}: {e}", root.display()))?;
            Reply::ok().obj("IFileSystem:save")
        }
        _ => return Ok(None),
    };
    Ok(Some(r))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar_dates() {
        let c = calendar(0);
        assert_eq!(&c[..8], &[0xB2, 0x07, 1, 1, 0, 0, 0, 0]);
        assert_eq!(u32::from_le_bytes(c[8..12].try_into().unwrap()), 4); // Thursday
        let t = 1_765_670_400; // 2025-12-14 00:00:00
        assert_eq!(civil(t / 86400), (2025, 12, 14));
        assert_eq!(days_from_civil(2025, 12, 14) * 86400, t);
    }
}
