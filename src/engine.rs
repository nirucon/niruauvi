//! What the window and the terminal share: the connection to the service,
//! the frames on their capture time, the motion of bars, caps and scope, the
//! even repaint clock and the picture's inputs.
//!
//! Frames are kept on the audio's time line (niruauvi_core::glide): a
//! picture shows the heights one presentation delay before now,
//! interpolated between the frames around that moment, moved by the glide.
//! Pictures come on an even clock (a timerfd, so the wake-up is exact to
//! the microsecond), not when a frame happens to arrive. In silence the
//! clock stops and nothing wakes up until the next frame with sound.
//!
//! The caller waits on [`Engine::wake_fd`] (an epoll descriptor that holds
//! the service's socket and the clock) and calls [`Engine::woke`] when it
//! is readable.

use crate::config::Config;
use crate::render::{Style, View};
use niruauvi_core::glide::{next_due, Delay, Glide, History, Motion, Smoothing};
use niruauvi_core::{Client, Hello};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

pub struct Engine {
    client: Option<Client>,
    hello: Hello,
    pub style: Style,
    pub smoothing: Smoothing,
    history: History,
    /// The heights at the shown moment, both channels side by side.
    heights: Vec<f32>,
    spread_buf: Vec<f32>,
    glide: [Glide; 2],
    delay: Delay,
    wave_l: Vec<f32>,
    wave_r: Vec<f32>,
    wave_peak: f32,
    bass: f32,
    last_step: Instant,
    pub status: Option<String>,
    retry_at: Option<Instant>,
    pub peaks: bool,
    /// The newest frame's capture time (for the trace).
    pub captured_ns: u64,
    pub silent: bool,
    trace: Option<std::fs::File>,
    dt: f32,
    /// The repaint period while anything moves.
    period: Duration,
    /// When the next picture is due; `None` while nothing moves.
    due: Option<Instant>,
    epoll: OwnedFd,
    timer: OwnedFd,
}

/// Bars rounded towards their neighbours: a bar is at least this fraction
/// of its neighbour, so the outline is a curve and not a comb.
fn spread_of(s: Style) -> f32 {
    if s.calm() {
        0.75
    } else {
        0.55
    }
}

/// The glide of a style: the smoothing setting's, slower still for Noir
/// (one calm line).
pub fn motion(s: Style, smoothing: Smoothing) -> Motion {
    let m = smoothing.motion();
    if s.calm() {
        Motion {
            attack: m.attack.max(0.06),
            gravity: m.gravity.min(1.5),
            blur: m.blur.max(0.6),
            settle_slow: m.settle_slow.max(0.25),
            settle_fast: m.settle_fast.max(0.02),
            settle_width: m.settle_width.max(0.2),
        }
    } else {
        m
    }
}

fn peak_hold(s: Style) -> f32 {
    if s.calm() {
        0.9
    } else {
        0.45
    }
}

fn cvt(r: libc::c_int) -> std::io::Result<libc::c_int> {
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

impl Engine {
    pub fn new(cfg: &Config, style: Style) -> Engine {
        let hello = Hello {
            bands: cfg.bands,
            fps: cfg.fps,
            stereo: true,
            raw: false,
            wave: style.wants_wave(),
            low_hz: cfg.low_hz,
            high_hz: cfg.high_hz,
            wave_points: 320,
        };
        let trace = std::env::var_os("NIRUAUVI_FRAMES").and_then(|p| std::fs::File::create(p).ok());
        // SAFETY: plain descriptor creation; the results are checked.
        let (epoll, timer) = unsafe {
            let e = cvt(libc::epoll_create1(libc::EPOLL_CLOEXEC)).expect("epoll_create1");
            let t = cvt(libc::timerfd_create(
                libc::CLOCK_MONOTONIC,
                libc::TFD_NONBLOCK | libc::TFD_CLOEXEC,
            ))
            .expect("timerfd_create");
            (OwnedFd::from_raw_fd(e), OwnedFd::from_raw_fd(t))
        };
        let mut glide = [Glide::default(), Glide::default()];
        for g in &mut glide {
            g.set_motion(motion(style, cfg.smoothing));
            g.set_peak_hold(peak_hold(style));
        }
        let mut e = Engine {
            client: None,
            hello,
            style,
            smoothing: cfg.smoothing,
            history: History::new(),
            heights: vec![0.0; 2 * cfg.bands as usize],
            spread_buf: Vec::new(),
            glide,
            delay: Delay::new(),
            wave_l: Vec::new(),
            wave_r: Vec::new(),
            wave_peak: 0.2,
            bass: 0.0,
            last_step: Instant::now(),
            status: None,
            retry_at: None,
            peaks: cfg.peaks,
            captured_ns: 0,
            silent: true,
            trace,
            dt: 1.0 / 60.0,
            period: Duration::from_nanos(1_000_000_000 / cfg.fps.max(1) as u64),
            due: None,
            epoll,
            timer,
        };
        e.watch(e.timer.as_raw_fd());
        let zero = vec![0.0; cfg.bands as usize];
        for g in &mut e.glide {
            g.step(&zero, 0.0);
        }
        e.connect();
        e
    }

    fn watch(&self, fd: RawFd) {
        let mut ev = libc::epoll_event {
            events: libc::EPOLLIN as u32,
            u64: fd as u64,
        };
        // SAFETY: valid descriptors and event.
        unsafe { libc::epoll_ctl(self.epoll.as_raw_fd(), libc::EPOLL_CTL_ADD, fd, &mut ev) };
    }

    fn connect(&mut self) {
        match Client::connect(&self.hello) {
            Ok(c) => {
                self.watch(c.fd());
                self.client = Some(c);
                self.status = None;
                self.retry_at = None;
            }
            Err(e) => {
                self.client = None;
                self.status = Some(format!("no audio service: {e}"));
                self.retry_at = Some(Instant::now() + Duration::from_secs(2));
            }
        }
    }

    /// Readable when a frame arrives or a picture is due.
    pub fn wake_fd(&self) -> RawFd {
        self.epoll.as_raw_fd()
    }

    pub fn set_style(&mut self, s: Style) {
        self.style = s;
        for g in &mut self.glide {
            g.set_motion(motion(s, self.smoothing));
            g.set_peak_hold(peak_hold(s));
        }
        if self.hello.wave != s.wants_wave() {
            self.hello.wave = s.wants_wave();
            if let Some(c) = self.client.as_ref() {
                let _ = c.hello(&self.hello);
            }
        }
        self.start_clock();
    }

    /// Pictures from now on, on the even clock.
    fn start_clock(&mut self) {
        if self.due.is_none() {
            let now = Instant::now();
            self.due = Some(now);
            // The first step after a pause moves one ordinary frame.
            self.last_step = now - self.period;
        }
    }

    fn arm(&self, at: Option<Instant>) {
        let mut spec = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
        };
        if let Some(at) = at {
            let ns =
                monotonic_ns() + at.saturating_duration_since(Instant::now()).as_nanos() as u64;
            // 0 disarms: never ask for that by accident.
            let ns = ns.max(1);
            spec.it_value.tv_sec = (ns / 1_000_000_000) as libc::time_t;
            spec.it_value.tv_nsec = (ns % 1_000_000_000) as libc::c_long;
        }
        // SAFETY: a valid timerfd and spec.
        unsafe {
            libc::timerfd_settime(
                self.timer.as_raw_fd(),
                libc::TFD_TIMER_ABSTIME,
                &spec,
                std::ptr::null_mut(),
            )
        };
    }

    /// The wake descriptor is readable: take the frames that came (each on
    /// its capture time) and the clock's tick. True when a picture is due.
    pub fn woke(&mut self) -> bool {
        let mut buf = [0u8; 8];
        // SAFETY: reading the 8-byte expiry count of our timerfd.
        let ticked = unsafe {
            libc::read(
                self.timer.as_raw_fd(),
                buf.as_mut_ptr() as *mut libc::c_void,
                8,
            )
        } == 8;
        let sound = self.read_frames();
        if sound && self.due.is_none() {
            self.start_clock();
            return true;
        }
        ticked || self.due.is_some_and(|d| Instant::now() >= d)
    }

    /// Every queued frame into the history. True when one arrived.
    fn read_frames(&mut self) -> bool {
        let Some(c) = self.client.as_mut() else {
            return false;
        };
        let mut got = false;
        loop {
            match c.try_next() {
                Ok(Some(f)) => {
                    got = true;
                    let now = Instant::now();
                    self.silent = f.silent;
                    let captured = if f.silent { 0 } else { f.captured_ns };
                    self.captured_ns = f.captured_ns;
                    let lag = (captured > 0)
                        .then(|| monotonic_ns().saturating_sub(captured))
                        .filter(|ns| *ns < 200_000_000)
                        .map(Duration::from_nanos);
                    let n = f.bands_per_channel;
                    self.spread_buf.clear();
                    if f.silent {
                        self.spread_buf.resize(2 * n, 0.0);
                    } else {
                        let l = f.channel(0);
                        let r = if f.channels > 1 { f.channel(1) } else { l };
                        self.spread_buf.extend_from_slice(l);
                        self.spread_buf.extend_from_slice(r);
                    }
                    if f.wave_points > 0 {
                        self.wave_l.clear();
                        self.wave_l.extend_from_slice(f.wave_of(0));
                        self.wave_r.clear();
                        self.wave_r.extend_from_slice(f.wave_of(if f.channels > 1 {
                            1
                        } else {
                            0
                        }));
                        let pk = self
                            .wave_l
                            .iter()
                            .chain(&self.wave_r)
                            .fold(0.0f32, |a, v| a.max(v.abs()));
                        // Fast up, slow down: quiet music still fills the scope.
                        if pk > self.wave_peak {
                            self.wave_peak += (pk - self.wave_peak) * 0.5;
                        } else {
                            self.wave_peak += (pk - self.wave_peak) * 0.02;
                        }
                    }
                    self.history.push(now, captured, lag, &self.spread_buf);
                }
                Ok(None) => break,
                Err(e) => {
                    self.client = None;
                    self.status = Some(format!("audio service stopped: {e}"));
                    self.retry_at = Some(Instant::now() + Duration::from_millis(300));
                    self.history.clear();
                    self.silent = true;
                    let zero = vec![0.0; 2 * self.hello.bands as usize];
                    self.history.push(Instant::now(), 0, None, &zero);
                    return true;
                }
            }
        }
        got
    }

    /// When [`Engine::tick`] wants to run: to reconnect.
    pub fn next_tick(&self) -> Option<Instant> {
        self.retry_at
    }

    /// Reconnect when it is time.
    pub fn tick(&mut self) {
        if self.retry_at.is_some_and(|t| Instant::now() >= t) {
            self.connect();
            self.start_clock();
            self.arm(self.due);
        }
    }

    /// Advance the motion to now: the heights one delay ago on the audio's
    /// time line, through the glide. True while anything still moves.
    pub fn step(&mut self) -> bool {
        let now = Instant::now();
        let dt = (now - self.last_step).as_secs_f32().clamp(0.0, 0.2);
        self.last_step = now;
        self.dt = dt;
        let target = now.checked_sub(self.delay.get()).unwrap_or(now);
        let n = self.hello.bands as usize;
        if !self.history.at(target, &mut self.heights) || self.heights.len() != 2 * n {
            self.heights.clear();
            self.heights.resize(2 * n, 0.0);
        }
        let newest = self.history.newest();
        if let Some((_, lag)) = newest {
            self.delay.update(lag, dt);
        }
        let k = spread_of(self.style);
        let mut still = true;
        for ch in 0..2 {
            let src = &mut self.heights[ch * n..(ch + 1) * n];
            if k > 0.0 && n > 2 {
                for i in 1..n {
                    let v = src[i - 1] * k;
                    if v > src[i] {
                        src[i] = v;
                    }
                }
                for i in (0..n - 1).rev() {
                    let v = src[i + 1] * k;
                    if v > src[i] {
                        src[i] = v;
                    }
                }
            }
            still &= self.glide[ch].step(src, dt);
        }
        let lows = (n / 8).max(1);
        let b = self.glide[0].shown()[..lows.min(self.glide[0].len())]
            .iter()
            .chain(&self.glide[1].shown()[..lows.min(self.glide[1].len())])
            .sum::<f32>()
            / (2 * lows) as f32;
        self.bass = b;
        let caught_up = newest.is_none_or(|(at, _)| target >= at);
        !(still && caught_up)
    }

    /// After a picture: keep the clock while `moving` (the motion, or the
    /// picture's own fading), else stop it until the next sound.
    pub fn schedule(&mut self, moving: bool) {
        let now = Instant::now();
        self.due = if moving {
            Some(next_due(self.due, now, self.period))
        } else {
            None
        };
        self.arm(self.due);
    }

    pub fn view(&self, scale: f32) -> View<'_> {
        View {
            left: self.glide[0].shown(),
            right: self.glide[1].shown(),
            peaks_left: self.glide[0].peaks(),
            peaks_right: self.glide[1].peaks(),
            wave_left: &self.wave_l,
            wave_right: &self.wave_r,
            wave_gain: if self.silent {
                1.0
            } else {
                (0.9 / self.wave_peak.max(0.06)).min(12.0)
            },
            bass: self.bass.clamp(0.0, 1.0),
            dt: self.dt,
            peaks: self.peaks,
            scale,
        }
    }

    /// Note a picture for `NIRUAUVI_FRAMES`: when it was drawn, the capture
    /// time of the audio it shows (CLOCK_MONOTONIC ns), silence, the
    /// tallest bar drawn, how long the drawing took (microseconds, from
    /// `started_ns`) and every bar's height (left, then right).
    pub fn traced(&mut self, started_ns: u64, drawn_ns: u64) {
        if let Some(f) = self.trace.as_mut() {
            let (l, r) = (self.glide[0].shown(), self.glide[1].shown());
            let mx = l.iter().chain(r).fold(0.0f32, |a, v| a.max(*v));
            let mut line = format!(
                "{drawn_ns} {} {} {mx:.4} {}",
                self.captured_ns,
                self.silent as u8,
                drawn_ns.saturating_sub(started_ns) / 1000
            );
            for v in l.iter().chain(r) {
                line.push_str(&format!(" {v:.4}"));
            }
            line.push('\n');
            let _ = f.write_all(line.as_bytes());
        }
    }
}

pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}
