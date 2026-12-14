//! BSD sockets (bsd:u / bsd:s) on top of host TCP. A connection to the nxlink port is turned
//! into a log stream: whatever the guest writes there (redirected stdout/stderr) is printed.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::time::Duration;

pub const NXLINK_PORT: u16 = 28771;
// FreeBSD errno values (the Switch's socket stack is BSD-derived)
pub const EBADF: u32 = 9;
pub const EAGAIN: u32 = 35;
pub const EOPNOTSUPP: u32 = 45;
pub const ECONNREFUSED: u32 = 61;

pub enum Sock {
    Unconnected { stream: bool, nonblock: bool },
    Log(Vec<u8>),
    Tcp { s: TcpStream, nonblock: bool },
}

#[derive(Default)]
pub struct Net {
    socks: HashMap<i32, Sock>,
    next: i32,
    /// where guest log lines go (stderr by default)
    pub log_prefix: String,
}

pub fn parse_sockaddr(b: &[u8]) -> Option<SocketAddrV4> {
    if b.len() < 8 || b[1] != 2 { return None; }
    Some(SocketAddrV4::new(Ipv4Addr::new(b[4], b[5], b[6], b[7]), u16::from_be_bytes([b[2], b[3]])))
}

pub fn sockaddr(a: SocketAddrV4) -> [u8; 16] {
    let mut o = [0u8; 16];
    o[0] = 16;
    o[1] = 2;
    o[2..4].copy_from_slice(&a.port().to_be_bytes());
    o[4..8].copy_from_slice(&a.ip().octets());
    o
}

impl Net {
    fn flush_log(buf: &mut Vec<u8>, all: bool) {
        while let Some(p) = buf.iter().position(|&c| c == b'\n') {
            let line: Vec<u8> = buf.drain(..=p).collect();
            eprint!("[guest] {}", String::from_utf8_lossy(&line));
        }
        if all && !buf.is_empty() {
            eprintln!("[guest] {}", String::from_utf8_lossy(buf));
            buf.clear();
        }
    }

    pub fn socket(&mut self, ty: u32) -> (i32, u32) {
        self.next += 1;
        let fd = self.next + 2; // keep clear of 0..2
        self.socks.insert(fd, Sock::Unconnected { stream: ty & 0xF == 1, nonblock: false });
        (fd, 0)
    }

    pub fn connect(&mut self, fd: i32, addr: Option<SocketAddrV4>) -> (i32, u32) {
        let Some(s) = self.socks.get_mut(&fd) else { return (-1, EBADF) };
        let Some(a) = addr else { return (-1, ECONNREFUSED) };
        let nonblock = matches!(s, Sock::Unconnected { nonblock: true, .. });
        if a.port() == NXLINK_PORT {
            *s = Sock::Log(Vec::new());
            return (0, 0);
        }
        match TcpStream::connect_timeout(&a.into(), Duration::from_secs(10)) {
            Ok(t) => {
                let _ = t.set_nodelay(true);
                let _ = t.set_read_timeout(Some(Duration::from_secs(30)));
                *s = Sock::Tcp { s: t, nonblock };
                (0, 0)
            }
            Err(e) => {
                if std::env::var_os("NET_TRACE").is_some() { eprintln!("[net] connect {a}: {e}"); }
                (-1, ECONNREFUSED)
            }
        }
    }

    pub fn send(&mut self, fd: i32, data: &[u8]) -> (i32, u32) {
        match self.socks.get_mut(&fd) {
            Some(Sock::Log(buf)) => {
                buf.extend_from_slice(data);
                Self::flush_log(buf, false);
                (data.len() as i32, 0)
            }
            Some(Sock::Tcp { s, .. }) => match s.write(data) {
                Ok(n) => (n as i32, 0),
                Err(_) => (-1, ECONNREFUSED),
            },
            Some(_) => (-1, 57), // ENOTCONN
            None => (-1, EBADF),
        }
    }

    pub fn recv(&mut self, fd: i32, cap: usize) -> (i32, u32, Vec<u8>) {
        match self.socks.get_mut(&fd) {
            Some(Sock::Tcp { s, nonblock }) => {
                let _ = s.set_nonblocking(*nonblock);
                let mut b = vec![0u8; cap.min(1 << 20)];
                match s.read(&mut b) {
                    Ok(n) => { b.truncate(n); (n as i32, 0, b) }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => (-1, EAGAIN, Vec::new()),
                    Err(_) => (-1, ECONNREFUSED, Vec::new()),
                }
            }
            Some(Sock::Log(_)) => (-1, EAGAIN, Vec::new()),
            Some(_) => (-1, 57, Vec::new()),
            None => (-1, EBADF, Vec::new()),
        }
    }

    pub fn set_nonblock(&mut self, fd: i32, on: bool) {
        match self.socks.get_mut(&fd) {
            Some(Sock::Unconnected { nonblock, .. }) | Some(Sock::Tcp { nonblock, .. }) => *nonblock = on,
            _ => {}
        }
    }

    pub fn is_nonblock(&self, fd: i32) -> bool {
        matches!(self.socks.get(&fd), Some(Sock::Unconnected { nonblock: true, .. }) | Some(Sock::Tcp { nonblock: true, .. }))
    }

    /// poll revents for one fd (POLLIN 1, POLLOUT 4, POLLNVAL 0x20)
    pub fn poll_one(&mut self, fd: i32, events: u16) -> u16 {
        match self.socks.get_mut(&fd) {
            None => 0x20,
            Some(Sock::Tcp { s, .. }) => {
                let mut r = events & 4;
                let _ = s.set_nonblocking(true);
                let mut b = [0u8; 1];
                match s.peek(&mut b) {
                    Ok(_) => r |= events & 1,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => r |= events & 1,
                }
                r
            }
            Some(_) => events & 4,
        }
    }

    pub fn close(&mut self, fd: i32) -> (i32, u32) {
        match self.socks.remove(&fd) {
            Some(Sock::Log(mut b)) => { Self::flush_log(&mut b, true); (0, 0) }
            Some(_) => (0, 0),
            None => (-1, EBADF),
        }
    }
}

/// Host name -> IPv4 addresses via the host resolver (numeric names pass through).
pub fn resolve(host: &str) -> Vec<Ipv4Addr> {
    use std::net::ToSocketAddrs;
    if let Ok(ip) = host.parse::<Ipv4Addr>() { return vec![ip]; }
    match (host, 0u16).to_socket_addrs() {
        Ok(it) => {
            let mut v: Vec<Ipv4Addr> = it.filter_map(|a| match a { std::net::SocketAddr::V4(a) => Some(*a.ip()), _ => None }).collect();
            v.dedup();
            v
        }
        Err(_) => Vec::new(),
    }
}

impl Net {
    /// A second handle to a connected TCP socket (the ssl service drives TLS over it).
    pub fn clone_stream(&self, fd: i32) -> Option<TcpStream> {
        match self.socks.get(&fd) { Some(Sock::Tcp { s, .. }) => s.try_clone().ok(), _ => None }
    }
}
