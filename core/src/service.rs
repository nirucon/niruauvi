//! The shared service: one capture for every consumer.
//!
//! The first consumer starts it (see [`crate::client`]); it listens on a
//! `SOCK_SEQPACKET` socket in `$XDG_RUNTIME_DIR/niruauvi/`, so every frame
//! is one message that arrives whole or not at all, and leaves three seconds
//! after the last consumer. One thread reads the audio; the main thread
//! sleeps in poll(2) on the socket, the consumers, an eventfd the reader
//! signals and a timerfd armed for the next due frame (absolute
//! CLOCK_MONOTONIC deadlines, so frames come at an even pace). In silence
//! the timer is disarmed: no frame, no wake-up, until sound returns.

use crate::capture::{self, Capture, Ring};
use crate::dsp::{self, BandMap, Fft, Leveler};
use crate::proto::{Frame, Hello, HELLO_LEN};
use crate::sock::{cstr, runtime_dir, seqpacket, sockaddr, socket_path};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

/// How long the service stays without consumers.
pub const LINGER_NS: u64 = 3_000_000_000;
/// Scope span: about 21 ms of audio.
const SCOPE_SPAN: usize = 1024;

fn check(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

struct Consumer {
    fd: OwnedFd,
    hello: Option<Hello>,
    map: Option<BandMap>,
    leveler: Leveler,
    period_ns: u64,
    next_ns: u64,
    last_ns: u64,
    /// Ring position of the previous frame (levels cover what came since).
    from: u64,
    seq: u32,
    /// The last frame sent was the silent one: wait for sound.
    resting: bool,
    db: Vec<f32>,
    heights: Vec<f32>,
}

impl Consumer {
    fn new(fd: OwnedFd) -> Self {
        Consumer {
            fd,
            hello: None,
            map: None,
            leveler: Leveler::default(),
            period_ns: 16_666_667,
            next_ns: 0,
            last_ns: 0,
            from: 0,
            seq: 0,
            resting: false,
            db: Vec::new(),
            heights: Vec::new(),
        }
    }

    fn configure(&mut self, h: Hello, now: u64) {
        let changed = self.hello.map(|o| (o.bands, o.low_hz, o.high_hz))
            != Some((h.bands, h.low_hz, h.high_hz));
        if changed {
            self.map = (h.bands > 0).then(|| {
                BandMap::new(
                    h.bands as usize,
                    h.low_hz as f32,
                    h.high_hz as f32,
                    capture::RATE as f32,
                )
            });
            self.leveler.reset();
        }
        self.hello = Some(h);
        self.period_ns = 1_000_000_000 / h.fps.max(1) as u64;
        self.next_ns = now;
        self.resting = false;
    }
}

/// Spectra of the current ring contents, computed once per ring position.
#[derive(Default)]
struct Cache {
    at: u64,
    valid: [bool; 3],
    big: [Vec<f32>; 3],
    small: [Vec<f32>; 3],
}

struct Snapshot {
    written: u64,
    newest_ns: u64,
    silent: bool,
    latest: [Vec<f32>; 2],
}

pub struct Options {
    pub device: String,
    /// Called once the socket listens (the detaching parent waits for it).
    pub ready: Option<Box<dyn FnOnce()>>,
    pub verbose: bool,
}

/// Run the service until the last consumer has been gone for
/// [`LINGER_NS`]. Returns Ok(false) when another service already runs.
pub fn serve(mut o: Options) -> io::Result<bool> {
    let dir = runtime_dir();
    std::fs::create_dir_all(&dir)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    // One service per user: the lock is held for the process lifetime.
    let lock_path = cstr(&dir.join("lock"))?;
    // SAFETY: plain open/flock.
    let lock = check(unsafe {
        libc::open(
            lock_path.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC,
            0o600,
        )
    })?;
    // SAFETY: lock is our descriptor.
    let _lock = unsafe { OwnedFd::from_raw_fd(lock) };
    if unsafe { libc::flock(lock, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        if let Some(r) = o.ready.take() {
            r();
        }
        return Ok(false);
    }
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = seqpacket()?;
    let (addr, len) = sockaddr(&path)?;
    // SAFETY: addr is a valid sockaddr_un of length len.
    check(unsafe {
        libc::bind(
            listener.as_raw_fd(),
            &addr as *const _ as *const libc::sockaddr,
            len,
        )
    })?;
    check(unsafe { libc::listen(listener.as_raw_fd(), 16) })?;
    if let Some(r) = o.ready.take() {
        r();
    }
    let result = run(&listener, &o);
    // Remove the socket only while it is still ours (the lock says so).
    let _ = std::fs::remove_file(&path);
    result.map(|_| true)
}

fn eventfd() -> io::Result<OwnedFd> {
    let fd = check(unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) })?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn timerfd() -> io::Result<OwnedFd> {
    let fd = check(unsafe {
        libc::timerfd_create(
            libc::CLOCK_MONOTONIC,
            libc::TFD_NONBLOCK | libc::TFD_CLOEXEC,
        )
    })?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn arm(timer: RawFd, at_ns: Option<u64>) {
    let ts = |ns: u64| libc::timespec {
        tv_sec: (ns / 1_000_000_000) as libc::time_t,
        tv_nsec: (ns % 1_000_000_000) as libc::c_long,
    };
    let spec = libc::itimerspec {
        it_interval: ts(0),
        // A zero value disarms; an absolute deadline in the past fires now.
        it_value: at_ns.map(|n| ts(n.max(1))).unwrap_or(ts(0)),
    };
    // SAFETY: valid itimerspec.
    unsafe {
        libc::timerfd_settime(timer, libc::TFD_TIMER_ABSTIME, &spec, std::ptr::null_mut());
    }
}

fn drain(fd: RawFd) {
    let mut b = [0u8; 8];
    // SAFETY: reading 8 bytes into a valid buffer.
    unsafe { libc::read(fd, b.as_mut_ptr() as *mut libc::c_void, 8) };
}

#[allow(clippy::needless_range_loop)]
fn run(listener: &OwnedFd, o: &Options) -> io::Result<()> {
    let wake = Arc::new(eventfd()?);
    let timer = timerfd()?;
    let w = Arc::clone(&wake);
    let signal: capture::Wake = Arc::new(move || {
        let one: u64 = 1;
        // SAFETY: an 8-byte write to our eventfd.
        unsafe { libc::write(w.as_raw_fd(), &one as *const u64 as *const libc::c_void, 8) };
    });
    let device = if o.device.is_empty() {
        std::env::var("NIRUAUVI_SOURCE").unwrap_or_else(|_| "@DEFAULT_MONITOR@".into())
    } else {
        o.device.clone()
    };
    let mut capture: Option<Capture> = None;
    let mut consumers: Vec<Consumer> = Vec::new();
    let mut idle_since: Option<u64> = Some(capture::monotonic_ns());
    let mut fft = Fft::new();
    let mut cache = Cache::default();
    let mut snap = Snapshot {
        written: 0,
        newest_ns: 0,
        silent: true,
        latest: [Vec::new(), Vec::new()],
    };
    let mut mono = Vec::new();
    let mut since = Vec::new();
    let mut frame = Frame::default();
    let mut out = Vec::with_capacity(4096);
    let mut reported_error = false;
    loop {
        // The next deadline: the earliest due consumer, else the linger end.
        let silent = capture
            .as_ref()
            .and_then(|c| c.ring.lock().ok().map(|r| r.silent))
            .unwrap_or(true);
        let due = consumers
            .iter()
            .filter(|c| c.hello.is_some() && !(silent && c.resting))
            .map(|c| c.next_ns)
            .min();
        let deadline = match (due, idle_since) {
            (Some(d), _) => Some(d),
            (None, Some(t)) => Some(t + LINGER_NS),
            (None, None) => None,
        };
        arm(timer.as_raw_fd(), deadline);
        let mut fds = vec![
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: timer.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        for c in &consumers {
            fds.push(libc::pollfd {
                fd: c.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        // SAFETY: fds is a valid array.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        let now = capture::monotonic_ns();
        if fds[1].revents != 0 {
            drain(wake.as_raw_fd());
            // Sound is back (or the capture failed): everyone is due now.
            for c in consumers.iter_mut() {
                if c.resting {
                    c.resting = false;
                    c.next_ns = now;
                }
            }
            if let Some(err) = capture
                .as_ref()
                .and_then(|c| c.ring.lock().ok().and_then(|r| r.error.clone()))
            {
                if !reported_error {
                    eprintln!("niruauvi: capture: {err}");
                    reported_error = true;
                }
            } else {
                reported_error = false;
            }
        }
        if fds[2].revents != 0 {
            drain(timer.as_raw_fd());
        }
        // Consumers: new hellos, departures.
        let mut gone = Vec::new();
        for (i, c) in consumers.iter_mut().enumerate() {
            let re = fds[3 + i].revents;
            if re == 0 {
                continue;
            }
            let mut b = [0u8; 64];
            loop {
                // SAFETY: valid buffer.
                let n = unsafe {
                    libc::recv(
                        c.fd.as_raw_fd(),
                        b.as_mut_ptr() as *mut libc::c_void,
                        b.len(),
                        0,
                    )
                };
                if n == 0 {
                    gone.push(i);
                    break;
                }
                if n < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() != io::ErrorKind::WouldBlock {
                        gone.push(i);
                    }
                    break;
                }
                match Hello::decode(&b[..n as usize]) {
                    Some(h) if n as usize >= HELLO_LEN => c.configure(h, now),
                    _ => {
                        gone.push(i);
                        break;
                    }
                }
            }
            if re & (libc::POLLHUP | libc::POLLERR) != 0 && !gone.contains(&i) {
                gone.push(i);
            }
        }
        for i in gone.into_iter().rev() {
            consumers.remove(i);
        }
        if fds[0].revents & libc::POLLIN != 0 {
            loop {
                // SAFETY: accept4 on our listener.
                let fd = unsafe {
                    libc::accept4(
                        listener.as_raw_fd(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                    )
                };
                if fd < 0 {
                    break;
                }
                // SAFETY: a new descriptor we own.
                consumers.push(Consumer::new(unsafe { OwnedFd::from_raw_fd(fd) }));
                if o.verbose {
                    eprintln!("niruauvi: consumer {} joined", consumers.len());
                }
            }
        }
        if consumers.is_empty() {
            let t = *idle_since.get_or_insert(now);
            if capture.is_some() {
                // Nobody listens: stop reading audio at once.
                capture = None;
            }
            if now >= t + LINGER_NS {
                return Ok(());
            }
            continue;
        }
        idle_since = None;
        if capture.is_none() {
            capture = Some(Capture::start(device.clone(), Arc::clone(&signal)));
        }
        let Some(cap) = capture.as_ref() else {
            continue;
        };
        if !consumers
            .iter()
            .any(|c| c.hello.is_some() && c.next_ns <= now + 500_000 && !(silent && c.resting))
        {
            continue;
        }
        if let Ok(r) = cap.ring.lock() {
            take(&r, &mut snap);
        }
        if cache.at != snap.written {
            cache.at = snap.written;
            cache.valid = [false; 3];
        }
        for c in consumers.iter_mut() {
            let Some(h) = c.hello else { continue };
            if c.next_ns > now + 500_000 || (snap.silent && c.resting) {
                continue;
            }
            let dt = if c.last_ns == 0 {
                c.period_ns as f32 / 1e9
            } else {
                (now - c.last_ns) as f32 / 1e9
            };
            c.last_ns = now;
            c.next_ns += c.period_ns;
            if c.next_ns <= now {
                // Fell behind (suspend, load): skip ahead, never burst.
                c.next_ns = now + c.period_ns;
            }
            let channels = h.channels();
            frame.seq = c.seq;
            c.seq = c.seq.wrapping_add(1);
            frame.captured_ns = snap.newest_ns;
            frame.silent = snap.silent;
            frame.channels = channels;
            frame.bands_per_channel = h.bands as usize;
            frame.wave_points = if h.wave { h.wave_points as usize } else { 0 };
            frame.rms.clear();
            frame.peak.clear();
            frame.bands.clear();
            frame.wave.clear();
            let span = (snap.written.saturating_sub(c.from) as usize).clamp(256, 8192);
            c.from = snap.written;
            if !snap.silent {
                if channels == 1 {
                    mono.clear();
                    mono.extend(
                        snap.latest[0]
                            .iter()
                            .zip(&snap.latest[1])
                            .map(|(a, b)| 0.5 * (a + b)),
                    );
                }
                for ch in 0..channels {
                    let src: &[f32] = if channels == 1 {
                        &mono
                    } else {
                        &snap.latest[ch]
                    };
                    let n = src.len();
                    since.clear();
                    since.extend_from_slice(&src[n.saturating_sub(span)..]);
                    let (rms, peak) = dsp::levels(&since);
                    frame.rms.push(rms);
                    frame.peak.push(peak);
                    if frame.wave_points > 0 {
                        let mut wv = Vec::new();
                        dsp::scope(src, SCOPE_SPAN, frame.wave_points, &mut wv);
                        frame.wave.extend_from_slice(&wv);
                    }
                }
                if let Some(map) = c.map.as_ref() {
                    // Both channels share one level scale (so L and R compare).
                    let mut all_db = std::mem::take(&mut c.db);
                    all_db.clear();
                    let mut one = Vec::new();
                    for ch in 0..channels {
                        let k = if channels == 1 { 2 } else { ch };
                        if !cache.valid[k] {
                            let src: &[f32] = if channels == 1 {
                                &mono
                            } else {
                                &snap.latest[ch]
                            };
                            fft.power(src, &mut cache.big[k], &mut cache.small[k]);
                            cache.valid[k] = true;
                        }
                        map.levels_db(&cache.big[k], &cache.small[k], &mut one);
                        all_db.extend_from_slice(&one);
                    }
                    c.leveler.level(&all_db, dt, false, h.raw, &mut c.heights);
                    frame.bands.extend_from_slice(&c.heights);
                    c.db = all_db;
                }
            } else {
                frame.rms.resize(channels, 0.0);
                frame.peak.resize(channels, 0.0);
                frame.bands.resize(channels * h.bands as usize, 0.0);
                frame.wave.resize(channels * frame.wave_points, 0.0);
            }
            frame.encode_into(&mut out);
            // SAFETY: a nonblocking send of one message; a full queue drops
            // this frame (the consumer is busy) rather than stalling others.
            unsafe {
                libc::send(
                    c.fd.as_raw_fd(),
                    out.as_ptr() as *const libc::c_void,
                    out.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            if snap.silent {
                c.resting = true;
            }
        }
    }
}

fn take(r: &Ring, s: &mut Snapshot) {
    s.written = r.written;
    s.newest_ns = r.newest_ns;
    s.silent = r.silent || r.error.is_some();
    r.latest(0, dsp::BIG, &mut s.latest[0]);
    r.latest(1, dsp::BIG, &mut s.latest[1]);
}

/// Fork into the background: the parent returns (to exit) once the child
/// reports the socket listening, or after two seconds. Call before any
/// thread exists.
pub fn detach() -> io::Result<Option<OwnedFd>> {
    let mut p = [0 as libc::c_int; 2];
    check(unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC) })?;
    // SAFETY: fork with no other threads running (the caller's contract).
    let pid = check(unsafe { libc::fork() })?;
    if pid > 0 {
        unsafe { libc::close(p[1]) };
        let mut fds = [libc::pollfd {
            fd: p[0],
            events: libc::POLLIN,
            revents: 0,
        }];
        unsafe { libc::poll(fds.as_mut_ptr(), 1, 2000) };
        unsafe { libc::close(p[0]) };
        std::process::exit(0);
    }
    unsafe {
        libc::close(p[0]);
        libc::setsid();
        // Never hold the caller's working directory.
        libc::chdir(c"/".as_ptr());
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        if null >= 0 {
            libc::dup2(null, 0);
            libc::dup2(null, 1);
            if std::env::var_os("NIRUAUVI_LOG").is_none() {
                libc::dup2(null, 2);
            }
            if null > 2 {
                libc::close(null);
            }
        }
    }
    // SAFETY: p[1] is ours.
    Ok(Some(unsafe { OwnedFd::from_raw_fd(p[1]) }))
}

/// Tell the waiting parent of [`detach`] that the service is ready.
pub fn signal_ready(fd: OwnedFd) {
    unsafe { libc::write(fd.as_raw_fd(), b"1".as_ptr() as *const libc::c_void, 1) };
}
