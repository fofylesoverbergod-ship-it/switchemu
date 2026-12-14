//! `ssl` service: TLS on the host (rustls + webpki roots) over a guest BSD socket.
//! libnx's ISslConnection takes the socket fd, then DoHandshake / Read / Write / Poll / Pending.
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

/// MAKERESULT(Module_Ssl = 123, desc)
pub const fn rc(desc: u32) -> u32 { 123 | (desc << 9) }
pub const WOULD_BLOCK: u32 = rc(204);
pub const CONN_CLOSED: u32 = rc(205); // reported when the peer is gone
pub const HANDSHAKE_FAIL: u32 = rc(1501);

#[derive(Default)]
pub struct Conn {
    pub fd: i32,
    pub host: String,
    pub verify: u32,
    pub io_mode: u32, // 1 blocking, 2 non-blocking
    tls: Option<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>,
}

#[derive(Default)]
pub struct Ssl {
    pub conns: HashMap<u32, Conn>,
    next: u32,
}

fn config() -> Arc<rustls::ClientConfig> {
    use std::sync::OnceLock;
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("tls versions")
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    })
    .clone()
}

fn trace() -> bool { std::env::var_os("NET_TRACE").is_some() }

impl Ssl {
    pub fn new_conn(&mut self) -> u32 {
        self.next += 1;
        self.conns.insert(self.next, Conn { io_mode: 1, verify: 3, ..Default::default() });
        self.next
    }

    pub fn handshake(&mut self, id: u32, net: &crate::net::Net) -> Result<(), u32> {
        let c = self.conns.get_mut(&id).ok_or(rc(1))?;
        let sock = net.clone_stream(c.fd).ok_or(CONN_CLOSED)?;
        let _ = sock.set_nonblocking(false);
        let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(30)));
        let name = rustls::pki_types::ServerName::try_from(c.host.clone()).map_err(|_| HANDSHAKE_FAIL)?;
        let mut conn = rustls::ClientConnection::new(config(), name).map_err(|_| HANDSHAKE_FAIL)?;
        let mut s = sock;
        while conn.is_handshaking() {
            if let Err(e) = conn.complete_io(&mut s) {
                if trace() { eprintln!("[ssl] handshake with {}: {e}", c.host); }
                return Err(HANDSHAKE_FAIL);
            }
        }
        if trace() { eprintln!("[ssl] handshake with {} ok ({:?})", c.host, conn.negotiated_cipher_suite().map(|s| s.suite())); }
        c.tls = Some(rustls::StreamOwned::new(conn, s));
        Ok(())
    }

    fn stream(&mut self, id: u32) -> Result<(&mut rustls::StreamOwned<rustls::ClientConnection, TcpStream>, bool), u32> {
        let c = self.conns.get_mut(&id).ok_or(rc(1))?;
        let nb = c.io_mode == 2;
        let t = c.tls.as_mut().ok_or(CONN_CLOSED)?;
        let _ = t.sock.set_nonblocking(nb);
        Ok((t, nb))
    }

    pub fn read(&mut self, id: u32, cap: usize) -> Result<Vec<u8>, u32> {
        let (t, _) = self.stream(id)?;
        let mut b = vec![0u8; cap.min(1 << 20)];
        match t.read(&mut b) {
            Ok(n) => { b.truncate(n); Ok(b) }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Err(WOULD_BLOCK),
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(Vec::new()),
            Err(e) => { if trace() { eprintln!("[ssl] read: {e}"); } Err(CONN_CLOSED) }
        }
    }

    pub fn write(&mut self, id: u32, d: &[u8]) -> Result<usize, u32> {
        let (t, _) = self.stream(id)?;
        let _ = t.sock.set_nonblocking(false); // finish whole records
        match t.write(d).and_then(|n| t.flush().map(|_| n)) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Err(WOULD_BLOCK),
            Err(e) => { if trace() { eprintln!("[ssl] write: {e}"); } Err(CONN_CLOSED) }
        }
    }

    /// Decrypted bytes ready to read without touching the socket.
    pub fn pending(&mut self, id: u32) -> usize {
        let Ok((t, _)) = self.stream(id) else { return 0 };
        t.conn.process_new_packets().map(|s| s.plaintext_bytes_to_read()).unwrap_or(0)
    }

    /// revents for POLLIN (1) / POLLOUT (4)
    pub fn poll(&mut self, id: u32, events: u32) -> u32 {
        let Ok((t, _)) = self.stream(id) else { return 0 };
        let mut r = events & 4;
        if events & 1 != 0 {
            let buffered = t.conn.process_new_packets().map(|s| s.plaintext_bytes_to_read()).unwrap_or(0);
            let _ = t.sock.set_nonblocking(true);
            let mut one = [0u8; 1];
            let readable = !matches!(t.sock.peek(&mut one), Err(ref e) if e.kind() == ErrorKind::WouldBlock);
            if buffered > 0 || readable { r |= 1; }
        }
        r
    }
}
