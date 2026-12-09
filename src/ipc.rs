use anyhow::{Context, Result};
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

static IPC_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcTransportKind {
    #[cfg(unix)]
    Unix,
    Tcp,
}

impl IpcTransportKind {
    /// Select default IPC transport for the current platform, with `AMERIM_IPC=tcp|unix` override.
    pub fn default_for_platform() -> Self {
        if let Ok(val) = std::env::var("AMERIM_IPC") {
            let lower = val.trim().to_ascii_lowercase();
            if lower == "tcp" {
                return IpcTransportKind::Tcp;
            }
            #[cfg(unix)]
            if lower == "unix" {
                return IpcTransportKind::Unix;
            }
        }
        #[cfg(unix)]
        {
            IpcTransportKind::Unix
        }
        #[cfg(not(unix))]
        {
            IpcTransportKind::Tcp
        }
    }
}

pub enum IpcListener {
    #[cfg(unix)]
    Unix {
        listener: UnixListener,
        sock_path: PathBuf,
        endpoint: String,
    },
    Tcp {
        listener: TcpListener,
        endpoint: String,
    },
}

impl IpcListener {
    pub fn bind(kind: IpcTransportKind) -> Result<(Self, String)> {
        let auth_token = generate_auth_token();
        match kind {
            #[cfg(unix)]
            IpcTransportKind::Unix => {
                let seq = IPC_COUNTER.fetch_add(1, Ordering::Relaxed);
                let sock_path = std::env::temp_dir()
                    .join(format!("amerim_{}_{}.sock", std::process::id(), seq));
                let _ = fs::remove_file(&sock_path);
                let listener = UnixListener::bind(&sock_path).with_context(|| {
                    format!("failed to bind Unix socket {}", sock_path.display())
                })?;
                listener.set_nonblocking(true)?;
                let endpoint = format!("unix://{}", sock_path.to_string_lossy());
                Ok((
                    IpcListener::Unix {
                        listener,
                        sock_path,
                        endpoint,
                    },
                    auth_token,
                ))
            }
            IpcTransportKind::Tcp => {
                let listener = TcpListener::bind("127.0.0.1:0")
                    .context("failed to bind loopback TCP listener for worker IPC")?;
                listener.set_nonblocking(true)?;
                let addr = listener.local_addr()?;
                let endpoint = format!("tcp://127.0.0.1:{}", addr.port());
                Ok((IpcListener::Tcp { listener, endpoint }, auth_token))
            }
        }
    }

    pub fn endpoint(&self) -> &str {
        match self {
            #[cfg(unix)]
            IpcListener::Unix { endpoint, .. } => endpoint,
            IpcListener::Tcp { endpoint, .. } => endpoint,
        }
    }

    pub fn accept_nonblocking(&self) -> io::Result<IpcStream> {
        match self {
            #[cfg(unix)]
            IpcListener::Unix { listener, .. } => {
                let (stream, _) = listener.accept()?;
                stream.set_nonblocking(false)?;
                Ok(IpcStream::Unix(stream))
            }
            IpcListener::Tcp { listener, .. } => {
                let (stream, _) = listener.accept()?;
                stream.set_nonblocking(false)?;
                let _ = stream.set_nodelay(true);
                Ok(IpcStream::Tcp(stream))
            }
        }
    }

    /// Take ownership of any temporary socket path so the accepted worker owns cleanup.
    pub fn take_cleanup_path(&mut self) -> Option<PathBuf> {
        match self {
            #[cfg(unix)]
            IpcListener::Unix { sock_path, .. } => Some(std::mem::take(sock_path)),
            IpcListener::Tcp { .. } => None,
        }
    }
}

impl Drop for IpcListener {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let IpcListener::Unix { sock_path, .. } = self {
            if !sock_path.as_os_str().is_empty() {
                let _ = fs::remove_file(sock_path);
            }
        }
    }
}

pub enum IpcStream {
    #[cfg(unix)]
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl IpcStream {
    pub fn try_clone(&self) -> io::Result<Self> {
        match self {
            #[cfg(unix)]
            IpcStream::Unix(s) => Ok(IpcStream::Unix(s.try_clone()?)),
            IpcStream::Tcp(s) => Ok(IpcStream::Tcp(s.try_clone()?)),
        }
    }

    pub fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            IpcStream::Unix(s) => s.set_read_timeout(dur),
            IpcStream::Tcp(s) => s.set_read_timeout(dur),
        }
    }
}

impl Read for IpcStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            IpcStream::Unix(s) => s.read(buf),
            IpcStream::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for IpcStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            IpcStream::Unix(s) => s.write(buf),
            IpcStream::Tcp(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            IpcStream::Unix(s) => s.flush(),
            IpcStream::Tcp(s) => s.flush(),
        }
    }
}

fn generate_auth_token() -> String {
    let mut hasher = blake3::Hasher::new();
    let pid = std::process::id();
    let seq = IPC_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.update(&pid.to_le_bytes());
    hasher.update(&seq.to_le_bytes());
    hasher.update(&nanos.to_le_bytes());
    // Mix OS-seeded RandomState entropy (uses getrandom / arc4random / BCryptGenRandom).
    for _ in 0..4 {
        let rs = RandomState::new();
        let mut h = rs.build_hasher();
        h.write_u64(seq as u64);
        hasher.update(&h.finish().to_le_bytes());
    }
    hasher.finalize().to_hex()[..32].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_listener_binds_and_roundtrips() {
        let (listener, tok1) = IpcListener::bind(IpcTransportKind::Tcp).unwrap();
        let (_, tok2) = IpcListener::bind(IpcTransportKind::Tcp).unwrap();
        assert_ne!(tok1, tok2);
        assert!(listener.endpoint().starts_with("tcp://127.0.0.1:"));

        let addr = listener.endpoint().trim_start_matches("tcp://").to_string();
        let mut client = TcpStream::connect(&addr).unwrap();
        client.write_all(b"ping\n").unwrap();

        let mut server = loop {
            match listener.accept_nonblocking() {
                Ok(s) => break s,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        };
        let mut buf = [0u8; 5];
        server.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping\n");
    }
}
