//! What the window and the terminal share: the connection to the service,
//! the motion of bars, caps, meters and scope, and the picture's inputs.

use crate::config::Config;
use crate::render::{Style, View};
use niruauvi_core::smooth::{Bars, Meter, Motion};
use niruauvi_core::{Client, Hello};
use std::io::Write;
use std::os::fd::RawFd;
use std::time::{Duration, Instant};

pub struct Engine {
    client: Option<Client>,
    hello: Hello,
    pub style: Style,
    left: Bars,
    right: Bars,
    pub meters: [Meter; 2],
    wave_l: Vec<f32>,
    wave_r: Vec<f32>,
    wave_peak: f32,
    bass: f32,
    last_step: Instant,
    /// Motion is still under way (draw again even without a new frame).
    moving: bool,
    /// A frame arrived since the last picture.
    fresh: bool,
    pub status: Option<String>,
    retry_at: Option<Instant>,
    pub peaks: bool,
    /// The newest frame's capture time and when it arrived (for latency).
    pub captured_ns: u64,
    pub silent: bool,
    trace: Option<std::fs::File>,
    dt: f32,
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
        let mut e = Engine {
            client: None,
            hello,
            style,
            left: Bars::new(motion(style)),
            right: Bars::new(motion(style)),
            meters: Default::default(),
            wave_l: Vec::new(),
            wave_r: Vec::new(),
            wave_peak: 0.2,
            bass: 0.0,
            last_step: Instant::now(),
            moving: false,
            fresh: false,
            status: None,
            retry_at: None,
            peaks: cfg.peaks,
            captured_ns: 0,
            silent: true,
            trace,
            dt: 1.0 / 60.0,
        };
        let zero = vec![0.0; cfg.bands as usize];
        e.left.set_target(&zero);
        e.right.set_target(&zero);
        e.connect();
        e
    }

    fn connect(&mut self) {
        match Client::connect(&self.hello) {
            Ok(c) => {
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

    pub fn fd(&self) -> Option<RawFd> {
        self.client.as_ref().map(Client::fd)
    }

    pub fn set_style(&mut self, s: Style) {
        self.style = s;
        self.left.motion = motion(s);
        self.right.motion = motion(s);
        if self.hello.wave != s.wants_wave() {
            self.hello.wave = s.wants_wave();
            if let Some(c) = self.client.as_ref() {
                let _ = c.hello(&self.hello);
            }
        }
        self.moving = true;
    }

    /// The service's socket is readable. True when a new frame arrived.
    pub fn readable(&mut self) -> bool {
        let Some(c) = self.client.as_mut() else {
            return false;
        };
        match c.latest() {
            Ok(Some(f)) => {
                self.captured_ns = f.captured_ns;
                self.silent = f.silent;
                if f.silent {
                    self.left.release();
                    self.right.release();
                    self.meters.iter_mut().for_each(|m| m.set(0.0, 0.0));
                } else {
                    let l = f.channel(0);
                    let r = if f.channels > 1 { f.channel(1) } else { l };
                    self.left.set_target(l);
                    self.right.set_target(r);
                    for ch in 0..2 {
                        let k = ch.min(f.channels - 1);
                        self.meters[ch].set(f.rms[k], f.peak[k]);
                    }
                    let lows = (l.len() / 8).max(1);
                    let b = l[..lows].iter().chain(&r[..lows.min(r.len())]).sum::<f32>()
                        / (2 * lows) as f32;
                    self.bass = b;
                }
                if f.wave_points > 0 {
                    self.wave_l.clear();
                    self.wave_l.extend_from_slice(f.wave_of(0));
                    self.wave_r.clear();
                    self.wave_r
                        .extend_from_slice(f.wave_of(if f.channels > 1 { 1 } else { 0 }));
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
                self.fresh = true;
                self.moving = true;
                true
            }
            Ok(None) => false,
            Err(e) => {
                self.client = None;
                self.status = Some(format!("audio service stopped: {e}"));
                self.retry_at = Some(Instant::now() + Duration::from_millis(300));
                self.moving = true;
                false
            }
        }
    }

    /// When the next picture is due without a new frame: while motion
    /// continues (falling bars after silence), at the configured rate; to
    /// reconnect; else never.
    pub fn next_tick(&self) -> Option<Instant> {
        let anim = (self.moving && (self.client.is_none() || self.silent))
            .then(|| self.last_step + Duration::from_secs_f32(1.0 / self.hello.fps as f32));
        match (anim, self.retry_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Reconnect when it is time.
    pub fn tick(&mut self) {
        if self.retry_at.is_some_and(|t| Instant::now() >= t) {
            self.connect();
        }
    }

    /// Advance motion to now. True while anything still moves.
    pub fn step(&mut self) -> bool {
        let now = Instant::now();
        let dt = (now - self.last_step).as_secs_f32();
        self.last_step = now;
        self.dt = dt;
        let a = self.left.step(dt);
        let b = self.right.step(dt);
        let m0 = self.meters[0].step(dt);
        let m1 = self.meters[1].step(dt);
        if self.silent {
            self.bass *= (-dt / 0.2).exp();
        }
        self.moving = !(a && b && m0 && m1) || self.fresh;
        self.fresh = false;
        self.moving
    }

    pub fn view(&self, scale: f32) -> View<'_> {
        View {
            left: &self.left.shown,
            right: &self.right.shown,
            peaks_left: &self.left.peaks,
            peaks_right: &self.right.peaks,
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
            let mx = self
                .left
                .shown
                .iter()
                .chain(&self.right.shown)
                .fold(0.0f32, |a, v| a.max(*v));
            let mut line = format!(
                "{drawn_ns} {} {} {mx:.4} {}",
                self.captured_ns,
                self.silent as u8,
                drawn_ns.saturating_sub(started_ns) / 1000
            );
            for v in self.left.shown.iter().chain(&self.right.shown) {
                line.push_str(&format!(" {v:.4}"));
            }
            line.push('\n');
            let _ = f.write_all(line.as_bytes());
        }
    }
}

pub fn motion(s: Style) -> Motion {
    if s.calm() {
        Motion::CALM
    } else {
        Motion::LIVELY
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
