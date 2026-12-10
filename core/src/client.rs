//! A consumer's end: connect to the service (starting it when it is not
//! running), say what to send, and read frames without blocking.
//!
//! The descriptor from [`Client::fd`] goes into the consumer's own poll
//! loop; when it is readable, [`Client::latest`] drains every queued frame
//! and returns the newest, so a consumer that was busy never draws stale
//! pictures one after another. In silence the service sends nothing, so the
//! consumer sleeps.

use crate::proto::{Frame, Hello};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub use crate::sock::socket_path;

pub struct Client {
    fd: OwnedFd,
    buf: Vec<u8>,
    frame: Frame,
}

/// Where the `niruauvi` program is: `$NIRUAUVI_BIN`, then `PATH`, then
/// `~/.local/bin`.
pub fn program() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("NIRUAUVI_BIN").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let p = dir.join("niruauvi");
        if is_executable(&p) {
            return Some(p);
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let p = home.join(".local/bin/niruauvi");
    is_executable(&p).then_some(p)
}

fn is_executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The service can be used: it runs, or the program to start it exists.
pub fn available() -> bool {
    socket_path().exists() || program().is_some()
}

fn connect_once() -> io::Result<OwnedFd> {
    let fd = crate::sock::seqpacket()?;
    let (addr, len) = crate::sock::sockaddr(&socket_path())?;
    // SAFETY: valid address. The socket is nonblocking; a unix connect
    // completes at once or fails.
    let r = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            &addr as *const _ as *const libc::sockaddr,
            len,
        )
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

impl Client {
    /// Connect, starting the service with `niruauvi daemon --detach` when
    /// none answers.
    pub fn connect(hello: &Hello) -> io::Result<Client> {
        let fd = match connect_once() {
            Ok(fd) => fd,
            Err(_) => {
                let prog = program().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "niruauvi is not installed")
                })?;
                // The detaching parent exits once the socket listens.
                let _ = std::process::Command::new(&prog)
                    .args(["daemon", "--detach"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                let until = Instant::now() + Duration::from_secs(2);
                loop {
                    match connect_once() {
                        Ok(fd) => break fd,
                        Err(e) if Instant::now() >= until => return Err(e),
                        Err(_) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
            }
        };
        let c = Client {
            fd,
            buf: vec![0u8; 65536],
            frame: Frame::default(),
        };
        c.hello(hello)?;
        Ok(c)
    }

    /// Connect only to a running service.
    pub fn connect_running(hello: &Hello) -> io::Result<Client> {
        let c = Client {
            fd: connect_once()?,
            buf: vec![0u8; 65536],
            frame: Frame::default(),
        };
        c.hello(hello)?;
        Ok(c)
    }

    /// New parameters (bands, rate, stereo...).
    pub fn hello(&self, h: &Hello) -> io::Result<()> {
        let b = h.encode();
        // SAFETY: valid buffer.
        let n = unsafe {
            libc::send(
                self.fd.as_raw_fd(),
                b.as_ptr() as *const libc::c_void,
                b.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Drain the queue: the newest frame, `Ok(None)` when nothing was
    /// queued, an error when the service went away.
    pub fn latest(&mut self) -> io::Result<Option<&Frame>> {
        let mut got = false;
        loop {
            // SAFETY: valid buffer.
            let n = unsafe {
                libc::recv(
                    self.fd.as_raw_fd(),
                    self.buf.as_mut_ptr() as *mut libc::c_void,
                    self.buf.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "the service stopped",
                ));
            }
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if self.frame.decode_into(&self.buf[..n as usize]) {
                got = true;
            }
        }
        Ok(got.then_some(&self.frame))
    }

    /// The next queued frame, oldest first (`Ok(None)` when nothing is
    /// queued), for a consumer that keeps every frame on its capture time.
    pub fn try_next(&mut self) -> io::Result<Option<&Frame>> {
        loop {
            // SAFETY: valid buffer.
            let n = unsafe {
                libc::recv(
                    self.fd.as_raw_fd(),
                    self.buf.as_mut_ptr() as *mut libc::c_void,
                    self.buf.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "the service stopped",
                ));
            }
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::WouldBlock {
                    return Ok(None);
                }
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if self.frame.decode_into(&self.buf[..n as usize]) {
                return Ok(Some(&self.frame));
            }
        }
    }

    /// Wait up to `timeout` for a frame (for simple programs and tests).
    pub fn wait(&mut self, timeout: Duration) -> io::Result<Option<&Frame>> {
        let mut p = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&mut p, 1, ms) };
        self.latest()
    }
}
