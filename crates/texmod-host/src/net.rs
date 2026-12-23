//! Transport abstraction shared by the host server and the injected proxy:
//! Windows named pipes and loopback TCP streams behind one byte-stream type.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Which wire transport a [`Stream`] or [`Listener`] uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Pipe,
    Tcp,
}

/// A connected duplex stream: either a loopback TCP socket or, on Windows, a
/// named-pipe handle.
pub enum Stream {
    Tcp(TcpStream),
    #[cfg(windows)]
    Pipe(crate::pipe::PipeStream),
}

impl Stream {
    /// Connect to `addr` over TCP (sets `TCP_NODELAY` best effort).
    pub fn connect_tcp(addr: impl ToSocketAddrs) -> io::Result<Self> {
        let stream = TcpStream::connect(addr)?;
        let _ = stream.set_nodelay(true);
        Ok(Self::Tcp(stream))
    }

    /// The transport this stream uses.
    pub fn transport(&self) -> Transport {
        match self {
            Self::Tcp(_) => Transport::Tcp,
            #[cfg(windows)]
            Self::Pipe(_) => Transport::Pipe,
        }
    }

    /// Number of bytes currently readable without blocking. `Ok(0)` means "no
    /// frame yet"; a closed TCP peer is reported as an error so the session loop
    /// exits instead of spinning.
    pub fn bytes_available(&self) -> io::Result<u32> {
        match self {
            Self::Tcp(stream) => tcp_bytes_available(stream),
            #[cfg(windows)]
            Self::Pipe(pipe) => pipe.bytes_available(),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.read(buf),
            #[cfg(windows)]
            Self::Pipe(pipe) => pipe.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.write(buf),
            #[cfg(windows)]
            Self::Pipe(pipe) => pipe.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.flush(),
            #[cfg(windows)]
            Self::Pipe(pipe) => pipe.flush(),
        }
    }
}

/// Non-blocking availability probe for a TCP stream. Uses `MSG_PEEK` in
/// non-blocking mode so a partial frame stays in the socket for `read_frame`.
fn tcp_bytes_available(stream: &TcpStream) -> io::Result<u32> {
    stream.set_nonblocking(true)?;
    let mut buf = [0u8; 1];
    let result = stream.peek(&mut buf);
    stream.set_nonblocking(false)?;
    match result {
        Ok(0) => Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "peer closed the connection",
        )),
        Ok(n) => Ok(n as u32),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(0),
        Err(e) => Err(e),
    }
}

/// A listener for either named pipes (Windows) or loopback TCP.
pub struct Listener {
    inner: ListenerInner,
}

enum ListenerInner {
    Tcp(TcpListener),
    #[cfg(windows)]
    Pipe(crate::pipe::PipeListener),
}

impl Listener {
    /// Bind a loopback TCP listener on an ephemeral port and return the chosen
    /// address.
    pub fn bind_tcp() -> io::Result<(Self, SocketAddr)> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let addr = listener.local_addr()?;
        Ok((
            Self {
                inner: ListenerInner::Tcp(listener),
            },
            addr,
        ))
    }

    /// Bind `\\.\pipe\<name>` (Windows only).
    #[cfg(windows)]
    pub fn bind_pipe(name: &str) -> io::Result<Self> {
        Ok(Self {
            inner: ListenerInner::Pipe(crate::pipe::PipeListener::bind(name)?),
        })
    }

    /// Block until a client connects.
    pub fn accept(&self) -> io::Result<Stream> {
        match &self.inner {
            ListenerInner::Tcp(listener) => {
                let (stream, _) = listener.accept()?;
                let _ = stream.set_nodelay(true);
                Ok(Stream::Tcp(stream))
            }
            #[cfg(windows)]
            ListenerInner::Pipe(pipe) => Ok(Stream::Pipe(pipe.accept()?)),
        }
    }
}

/// Fresh per-run authentication token: 128 bits of hex from a small
/// splitmix64 PRNG seeded with time, pid, a counter and a stack address (no
/// new dependencies).
pub fn random_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut state = (now.as_nanos() as u64)
        ^ ((std::process::id() as u64) << 32)
        ^ COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let stack = &state as *const u64 as u64;
    state ^= stack.rotate_left(19) ^ 0xA24B_AED4_963E_E407;
    let mut out = String::with_capacity(32);
    for _ in 0..2 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        out.push_str(&format!("{z:016x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn random_tokens_are_hex_and_distinct() {
        let a = random_token();
        let b = random_token();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()), "{a}");
        assert_ne!(a, b);
    }

    #[test]
    fn tcp_bytes_available_sees_peeked_data_without_consuming_it() {
        let (listener, addr) = Listener::bind_tcp().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = Stream::connect_tcp(addr).unwrap();
            stream.write_all(b"hello").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        let mut server = listener.accept().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if server.bytes_available().unwrap() > 0 {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no bytes observed");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut buf = [0u8; 5];
        server.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"hello");
        client.join().unwrap();
    }
}
