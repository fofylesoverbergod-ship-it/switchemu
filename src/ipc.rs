// HIPC transport + CMIF protocol (incl. domains), and HLE service implementations.
use crate::kernel::{Kernel, Obj, ERR_INVALID_HANDLE, OK};
use crate::mem::Memory;

const SFCI: u32 = 0x4943_4653;
const SFCO: u32 = 0x4F43_4653;

#[derive(Default, Debug)]
pub struct Bufs {
    pub x: Vec<(u64, usize)>, // send statics
    pub a: Vec<(u64, usize)>, // send buffers
    pub b: Vec<(u64, usize)>, // recv buffers
    pub c: Vec<(u64, usize)>, // recv list (pointer out)
}

pub struct Req<'a> {
    pub kind: &'a str,
    pub obj: u32,
    pub cmd: u32,
    pub params: Vec<u8>,
    pub bufs: Bufs,
    pub copy_in: Vec<u32>,
    pub move_in: Vec<u32>,
}

impl Req<'_> {
    pub fn u32_at(&self, off: usize) -> u32 {
        self.u64_at(off) as u32
    }
    pub fn u64_at(&self, off: usize) -> u64 {
        let mut b = [0u8; 8];
        let end = (off + 8).min(self.params.len());
        if off < end {
            b[..end - off].copy_from_slice(&self.params[off..end]);
        }
        u64::from_le_bytes(b)
    }
}

pub struct Reply {
    pub result: u32,
    pub data: Vec<u8>,
    pub objects: Vec<String>, // new service objects returned (domain ids or move handles)
    pub copy: Vec<u32>,
    pub moves: Vec<u32>,
    pub generic: bool,
}

impl Reply {
    pub fn ok() -> Self {
        Reply { result: 0, data: Vec::new(), objects: Vec::new(), copy: Vec::new(), moves: Vec::new(), generic: false }
    }
    pub fn data(mut self, d: &[u8]) -> Self {
        self.data.extend_from_slice(d);
        self
    }
    pub fn err(code: u32) -> Self {
        Reply { result: code, ..Reply::ok() }
    }
    pub fn obj(mut self, kind: &str) -> Self {
        self.objects.push(kind.to_string());
        self
    }
}

fn rd32(m: &[u8], w: usize) -> u32 {
    u32::from_le_bytes(m[w * 4..w * 4 + 4].try_into().unwrap())
}

pub fn handle(k: &mut Kernel, mem: &mut Memory, tls: u64, h: u32) -> Result<u64, String> {
    let obj_id = match k.handles.get(&h) {
        Some(Obj::Session(id)) => *id,
        _ => return Ok(ERR_INVALID_HANDLE),
    };
    let mut m = vec![0u8; 0x100];
    mem.read(tls, &mut m).map_err(|f| format!("TLS fault {:#x}", f.0))?;

    // --- HIPC header ---
    let w0 = rd32(&m, 0);
    let w1 = rd32(&m, 1);
    let ty = w0 & 0xFFFF;
    let (nx, na, nb, nw) = ((w0 >> 16) & 0xF, (w0 >> 20) & 0xF, (w0 >> 24) & 0xF, (w0 >> 28) & 0xF);
    let num_data = (w1 & 0x3FF) as usize;
    let recv_mode = (w1 >> 10) & 0xF;
    let mut w = 2usize;
    let mut copy_in = Vec::new();
    let mut move_in = Vec::new();
    if w1 >> 31 == 1 {
        let sh = rd32(&m, w);
        w += 1;
        if sh & 1 == 1 {
            w += 2; // pid
        }
        for _ in 0..((sh >> 1) & 0xF) { copy_in.push(rd32(&m, w)); w += 1; }
        for _ in 0..((sh >> 5) & 0xF) { move_in.push(rd32(&m, w)); w += 1; }
    }
    let mut bufs = Bufs::default();
    for _ in 0..nx {
        let (d0, d1) = (rd32(&m, w) as u64, rd32(&m, w + 1) as u64);
        let addr = d1 | (((d0 >> 12) & 0xF) << 32) | (((d0 >> 6) & 0x7) << 36);
        bufs.x.push((addr, (d0 >> 16) as usize));
        w += 2;
    }
    for i in 0..(na + nb + nw) {
        let (d0, d1, d2) = (rd32(&m, w) as u64, rd32(&m, w + 1) as u64, rd32(&m, w + 2) as u64);
        let size = d0 | (((d2 >> 24) & 0xF) << 32);
        let addr = d1 | (((d2 >> 28) & 0xF) << 32) | (((d2 >> 2) & 0x7) << 36);
        if i < na { bufs.a.push((addr, size as usize)) } else if i < na + nb { bufs.b.push((addr, size as usize)) }
        w += 3;
    }
    let data_start_w = w;
    if recv_mode >= 2 {
        let n = if recv_mode == 2 { 1 } else { recv_mode - 2 };
        let mut rw = data_start_w + num_data;
        for _ in 0..n {
            if rw + 2 > 0x40 { break; }
            let (d0, d1) = (rd32(&m, rw) as u64, rd32(&m, rw + 1) as u64);
            bufs.c.push((d0 | ((d1 & 0xFFFF) << 32), (d1 >> 16) as usize));
            rw += 2;
        }
    }
    // CMIF payload starts 16-byte aligned.
    let mut p = (data_start_w * 4 + 15) & !15;

    let session_domain = k.objects[obj_id as usize].domain;
    let mut target = obj_id;
    let mut in_domain = false;
    if ty == 2 {
        k.handles.remove(&h);
        return Ok(OK);
    }
    if session_domain && (ty == 4 || ty == 6) {
        let dtype = m[p];
        let oid = u32::from_le_bytes(m[p + 4..p + 8].try_into().unwrap());
        p += 16;
        if dtype == 2 {
            // close domain object
            write_reply(mem, tls, &Reply::ok(), &[], false, true)?;
            return Ok(OK);
        }
        target = oid;
        in_domain = true;
    }
    if u32::from_le_bytes(m[p..p + 4].try_into().unwrap()) != SFCI {
        return Err(format!("bad CMIF magic in request to {} (type {ty})", k.objects[obj_id as usize].kind));
    }
    let cmd = u32::from_le_bytes(m[p + 8..p + 12].try_into().unwrap());
    let pend = (data_start_w + num_data) * 4;
    let params = m[(p + 16).min(pend)..pend.max(p + 16).min(0x100)].to_vec();

    if ty == 5 || ty == 7 {
        // Control requests
        let rep = match cmd {
            0 => {
                k.objects[obj_id as usize].domain = true;
                Reply::ok().data(&obj_id.to_le_bytes())
            }
            3 => Reply::ok().data(&0x8000u16.to_le_bytes()),
            2 | 4 => {
                let nh = k.new_handle(Obj::Session(obj_id));
                let mut r = Reply::ok();
                r.moves.push(nh);
                r
            }
            _ => return Err(format!("unknown control cmd {cmd}")),
        };
        write_reply(mem, tls, &rep, &[], false, false)?;
        return Ok(OK);
    }

    let kind = k.objects.get(target as usize).map(|o| o.kind.clone()).ok_or("bad domain object id")?;
    let req = Req { kind: &kind, obj: target, cmd, params, bufs, copy_in, move_in };
    let rep = crate::services::dispatch(k, mem, &req)?;
    if k.ipc_log || rep.generic {
        eprintln!("[ipc] {}{} cmd {} -> {:#x}{}", kind, if in_domain { " (domain)" } else { "" }, cmd, rep.result,
            if rep.generic { " [stub]" } else { "" });
    }

    // Materialize returned objects.
    let mut ids = Vec::new();
    let mut rep = rep;
    if rep.generic {
        // Unknown command: succeed with zeroed output. Outside a domain also hand out child
        // objects and signaled events, so callers expecting handles get valid ones.
        rep.data = vec![0u8; 0x40];
        if !in_domain {
            for _ in 0..2 {
                rep.objects.push(format!("{kind}#{cmd}"));
                let e = k.new_handle(Obj::Event(true));
                rep.copy.push(e);
            }
        }
    }
    for o in rep.objects.clone() {
        let id = k.new_object(&o);
        if in_domain {
            ids.push(id);
        } else {
            let nh = k.new_handle(Obj::Session(id));
            rep.moves.push(nh);
        }
    }
    write_reply(mem, tls, &rep, &ids, in_domain, false)?;
    Ok(OK)
}

fn write_reply(mem: &mut Memory, tls: u64, r: &Reply, ids: &[u32], domain: bool, empty: bool) -> Result<(), String> {
    let mut words: Vec<u32> = vec![0, 0];
    let has_special = !r.copy.is_empty() || !r.moves.is_empty();
    if has_special {
        words.push(((r.copy.len() as u32) << 1) | ((r.moves.len() as u32) << 5));
        words.extend(&r.copy);
        words.extend(&r.moves);
    }
    let data_start = words.len();
    while (words.len() * 4) % 16 != 0 {
        words.push(0);
    }
    let mut payload: Vec<u8> = Vec::new();
    if domain {
        payload.extend((ids.len() as u32).to_le_bytes());
        payload.extend([0u8; 12]);
    }
    if !empty {
        payload.extend(SFCO.to_le_bytes());
        payload.extend(0u32.to_le_bytes());
        payload.extend(r.result.to_le_bytes());
        payload.extend(0u32.to_le_bytes());
        payload.extend(&r.data);
        for id in ids {
            payload.extend(id.to_le_bytes());
        }
    }
    while payload.len() % 4 != 0 {
        payload.push(0);
    }
    for c in payload.chunks(4) {
        words.push(u32::from_le_bytes(c.try_into().unwrap()));
    }
    let num_data = (words.len() - data_start) as u32;
    words[1] = num_data | if has_special { 1 << 31 } else { 0 };
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    if bytes.len() > 0x100 {
        return Err("IPC reply too large".into());
    }
    mem.write(tls, &bytes).map_err(|f| format!("TLS write fault {:#x}", f.0))
}
