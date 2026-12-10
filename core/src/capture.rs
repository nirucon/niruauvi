//! Capture of the default sink's monitor through the PulseAudio simple API
//! (PipeWire's pulse server on NIRUX), loaded with dlopen so the program
//! starts and explains itself on a machine without libpulse.
//!
//! A reader thread keeps the newest samples of both channels in a ring.
//! While there is sound it reads 1/60 s fragments. After three seconds of
//! silence it reopens the stream with 100 ms fragments, after thirty with
//! 250 ms ones, so a quiet desktop costs a handful of wake-ups per second;
//! the first loud fragment switches back and wakes the service.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const RATE: u32 = 48000;
pub const CHANNELS: usize = 2;
/// Samples kept per channel.
pub const RING: usize = 16384;
const FAST_FRAG: u32 = RATE / 60;
const SLOW_FRAG: u32 = RATE / 10;
const SLEEP_FRAG: u32 = RATE / 4;
const SILENT_AFTER: f32 = 1.0;
const SLOW_AFTER: f32 = 3.0;
const SLEEP_AFTER: f32 = 30.0;

#[repr(C)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct BufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

const PA_SAMPLE_FLOAT32LE: c_int = 5;
const PA_STREAM_RECORD: c_int = 2;

type NewFn = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const SampleSpec,
    *const c_void,
    *const BufferAttr,
    *mut c_int,
) -> *mut c_void;
type ReadFn = unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_int) -> c_int;
type FreeFn = unsafe extern "C" fn(*mut c_void);
type ErrFn = unsafe extern "C" fn(c_int) -> *const c_char;

struct Pulse {
    new: NewFn,
    read: ReadFn,
    free: FreeFn,
    strerror: ErrFn,
}

fn sym<T: Copy>(lib: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: dlsym on a live handle; the caller names the right type.
    let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
    if p.is_null() {
        None
    } else {
        // SAFETY: T is a function pointer type of the symbol's signature.
        Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
    }
}

impl Pulse {
    fn load() -> Result<Pulse, String> {
        let name = c"libpulse-simple.so.0";
        // SAFETY: plain dlopen; the handle is never closed (process lifetime).
        let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err("libpulse-simple.so.0 is not installed (package libpulse0, libpulse or libpulseaudio)".into());
        }
        let missing = |s: &str| format!("libpulse-simple lacks {s}");
        Ok(Pulse {
            new: sym(lib, c"pa_simple_new").ok_or_else(|| missing("pa_simple_new"))?,
            read: sym(lib, c"pa_simple_read").ok_or_else(|| missing("pa_simple_read"))?,
            free: sym(lib, c"pa_simple_free").ok_or_else(|| missing("pa_simple_free"))?,
            strerror: sym(lib, c"pa_strerror").ok_or_else(|| missing("pa_strerror"))?,
        })
    }

    fn error(&self, e: c_int) -> String {
        // SAFETY: pa_strerror returns a static string or null.
        let p = unsafe { (self.strerror)(e) };
        if p.is_null() {
            format!("pulse error {e}")
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    }
}

struct Stream<'a> {
    pa: &'a Pulse,
    s: *mut c_void,
}

impl<'a> Stream<'a> {
    fn open(pa: &'a Pulse, device: &str, frag_frames: u32) -> Result<Self, String> {
        let spec = SampleSpec {
            format: PA_SAMPLE_FLOAT32LE,
            rate: RATE,
            channels: CHANNELS as u8,
        };
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: frag_frames * CHANNELS as u32 * 4,
        };
        let app = CString::new("NIRUAUVI").unwrap_or_default();
        let dev = CString::new(device).map_err(|_| "bad device name".to_string())?;
        let stream = CString::new("visualiser").unwrap_or_default();
        let mut err: c_int = 0;
        // SAFETY: every pointer is valid for the call; the result is owned.
        let s = unsafe {
            (pa.new)(
                std::ptr::null(),
                app.as_ptr(),
                PA_STREAM_RECORD,
                dev.as_ptr(),
                stream.as_ptr(),
                &spec,
                std::ptr::null(),
                &attr,
                &mut err,
            )
        };
        if s.is_null() {
            return Err(pa.error(err));
        }
        Ok(Stream { pa, s })
    }

    fn read(&mut self, buf: &mut [f32]) -> Result<(), String> {
        let mut err: c_int = 0;
        // SAFETY: buf is valid for its byte length.
        let r = unsafe {
            (self.pa.read)(
                self.s,
                buf.as_mut_ptr() as *mut c_void,
                std::mem::size_of_val(buf),
                &mut err,
            )
        };
        if r < 0 {
            Err(self.pa.error(err))
        } else {
            Ok(())
        }
    }
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        // SAFETY: s came from pa_simple_new and is freed once.
        unsafe { (self.pa.free)(self.s) };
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

/// The newest samples, shared between the reader and the service.
pub struct Ring {
    ch: [Vec<f32>; CHANNELS],
    /// Frames written since the start (the next write position).
    pub written: u64,
    /// CLOCK_MONOTONIC of the newest frame.
    pub newest_ns: u64,
    /// Nothing above the silence level for a second.
    pub silent: bool,
    pub error: Option<String>,
}

impl Default for Ring {
    fn default() -> Self {
        Ring {
            ch: [vec![0.0; RING], vec![0.0; RING]],
            written: 0,
            newest_ns: 0,
            silent: true,
            error: None,
        }
    }
}

impl Ring {
    pub fn push(&mut self, interleaved: &[f32], now_ns: u64) {
        for f in interleaved.chunks_exact(CHANNELS) {
            let i = (self.written % RING as u64) as usize;
            self.ch[0][i] = f[0];
            self.ch[1][i] = f[1];
            self.written += 1;
        }
        self.newest_ns = now_ns;
    }

    /// The newest `n` samples of channel `c` (oldest first) into `out`.
    pub fn latest(&self, c: usize, n: usize, out: &mut Vec<f32>) {
        out.clear();
        let n = n.min(RING).min(self.written as usize);
        let start = self.written - n as u64;
        for k in 0..n as u64 {
            out.push(self.ch[c][((start + k) % RING as u64) as usize]);
        }
    }

    /// Samples of channel `c` written after position `from` (at most
    /// `max`, the newest ones).
    pub fn since(&self, c: usize, from: u64, max: usize, out: &mut Vec<f32>) {
        let n = self
            .written
            .saturating_sub(from)
            .min(max as u64)
            .min(RING as u64) as usize;
        self.latest(c, n, out);
    }
}

/// The reader thread.
pub struct Capture {
    pub ring: Arc<Mutex<Ring>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// What wakes the service: sound came back, or the capture failed.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

impl Capture {
    pub fn start(device: String, wake: Wake) -> Capture {
        let ring = Arc::new(Mutex::new(Ring::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let r = Arc::clone(&ring);
        let s = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("niruauvi-capture".into())
            .spawn(move || reader(device, r, s, wake))
            .ok();
        Capture { ring, stop, thread }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The reader notices at its next fragment (at most 250 ms).
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn reader(device: String, ring: Arc<Mutex<Ring>>, stop: Arc<AtomicBool>, wake: Wake) {
    let pa = match Pulse::load() {
        Ok(p) => p,
        Err(e) => {
            if let Ok(mut r) = ring.lock() {
                r.error = Some(e);
            }
            wake();
            return;
        }
    };
    let backoff = Condvar::new();
    let gate = Mutex::new(());
    let mut retry = Duration::from_millis(500);
    while !stop.load(Ordering::Relaxed) {
        match run_stream(&pa, &device, &ring, &stop, &wake) {
            Ok(()) => return,
            Err(e) => {
                if let Ok(mut r) = ring.lock() {
                    r.error = Some(e);
                    r.silent = true;
                }
                wake();
                let g = gate.lock().unwrap_or_else(|e| e.into_inner());
                let _ = backoff.wait_timeout(g, retry);
                retry = (retry * 2).min(Duration::from_secs(10));
            }
        }
    }
}

fn run_stream(
    pa: &Pulse,
    device: &str,
    ring: &Mutex<Ring>,
    stop: &AtomicBool,
    wake: &Wake,
) -> Result<(), String> {
    let mut frag = FAST_FRAG;
    let mut stream = Stream::open(pa, device, frag)?;
    if let Ok(mut r) = ring.lock() {
        r.error = None;
    }
    let mut buf = vec![0f32; frag as usize * CHANNELS];
    let mut quiet_for = 0.0f32;
    let mut last = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        stream.read(&mut buf)?;
        let now_ns = monotonic_ns();
        let now = Instant::now();
        let dt = (now - last).as_secs_f32();
        last = now;
        let (rms, _) = crate::dsp::levels(&buf);
        let loud = crate::dsp::to_db(rms) > crate::dsp::SILENCE_DB;
        let mut woke = false;
        if let Ok(mut r) = ring.lock() {
            r.push(&buf, now_ns);
            if loud {
                quiet_for = 0.0;
                if r.silent {
                    r.silent = false;
                    woke = true;
                }
            } else {
                quiet_for += dt;
                if quiet_for > SILENT_AFTER && !r.silent {
                    r.silent = true;
                }
            }
        }
        if woke {
            wake();
        }
        let want = if quiet_for > SLEEP_AFTER {
            SLEEP_FRAG
        } else if quiet_for > SLOW_AFTER {
            SLOW_FRAG
        } else {
            FAST_FRAG
        };
        if want != frag {
            frag = want;
            drop(stream);
            stream = Stream::open(pa, device, frag)?;
            buf = vec![0f32; frag as usize * CHANNELS];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_keeps_the_newest_samples() {
        let mut r = Ring::default();
        let data: Vec<f32> = (0..(RING + 10) * 2).map(|i| i as f32).collect();
        r.push(&data, 5);
        let mut out = Vec::new();
        r.latest(0, 4, &mut out);
        let n = (RING + 10) as f32;
        assert_eq!(
            out,
            vec![
                (n - 4.0) * 2.0,
                (n - 3.0) * 2.0,
                (n - 2.0) * 2.0,
                (n - 1.0) * 2.0
            ]
        );
        r.since(1, r.written - 2, 100, &mut out);
        assert_eq!(out, vec![(n - 2.0) * 2.0 + 1.0, (n - 1.0) * 2.0 + 1.0]);
        assert_eq!(r.newest_ns, 5);
    }
}
