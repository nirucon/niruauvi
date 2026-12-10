//! Measurement helpers for tools/bench.sh (hidden `niruauvi bench ...`):
//!
//! - `bench play PATTERN SECONDS LOG`: plays a test signal through the
//!   default sink and logs, per tone burst, the CLOCK_MONOTONIC time its
//!   first sample reaches the sink (write time plus the stream latency).
//!   PATTERN: `bursts` (0.3 s tone, 0.7 s quiet), `cold` (a burst after
//!   six seconds of silence), `music` (pink noise with drums and tones)
//!   or `silence`.
//! - `bench listen SECONDS LOG [FPS] [BANDS]`: a consumer of the service;
//!   logs per frame its arrival time, capture time, silent flag and the
//!   tallest band.
//! - `bench cava BARS SECONDS LOG`: reads CAVA's raw 16-bit output on
//!   stdin and logs per frame its arrival time and tallest bar.

use crate::engine::monotonic_ns;
use niruauvi_core::{Client, Hello};
use std::ffi::{c_char, c_int, c_void};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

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
type WriteFn = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
type LatencyFn = unsafe extern "C" fn(*mut c_void, *mut c_int) -> u64;
type DrainFn = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
type FreeFn = unsafe extern "C" fn(*mut c_void);

const RATE: u32 = 48000;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    }
}

/// Pink noise (Paul Kellet's filter).
struct Pink {
    b: [f32; 7],
    rng: Rng,
}
impl Pink {
    fn next(&mut self) -> f32 {
        let w = self.rng.next();
        let b = &mut self.b;
        b[0] = 0.99886 * b[0] + w * 0.0555179;
        b[1] = 0.99332 * b[1] + w * 0.0750759;
        b[2] = 0.96900 * b[2] + w * 0.1538520;
        b[3] = 0.86650 * b[3] + w * 0.3104856;
        b[4] = 0.55000 * b[4] + w * 0.5329522;
        b[5] = -0.7616 * b[5] - w * 0.0168980;
        let o = b[0] + b[1] + b[2] + b[3] + b[4] + b[5] + b[6] + w * 0.5362;
        b[6] = w * 0.115926;
        o * 0.11
    }
}

/// Sample `i` of `pattern`, stereo; and whether a burst starts there.
fn sample(pattern: &str, i: usize, pink: &mut Pink) -> ([f32; 2], bool) {
    let t = i as f32 / RATE as f32;
    let tone = |f: f32| (2.0 * std::f32::consts::PI * f * t).sin();
    match pattern {
        "music" => {
            // A beat at 120 bpm (kick, then a hat), a pad and pink noise.
            let beat = t % 0.5;
            let kick = if beat < 0.12 {
                (1.0 - beat / 0.12).powi(2)
                    * (2.0 * std::f32::consts::PI * (60.0 + 90.0 * (1.0 - beat / 0.12)) * beat)
                        .sin()
            } else {
                0.0
            };
            let hat_t = (t + 0.25) % 0.5;
            let n = pink.next();
            let hat = if hat_t < 0.04 {
                (1.0 - hat_t / 0.04) * n * 2.0
            } else {
                0.0
            };
            let pad = 0.12
                * (tone(220.0) + 0.6 * tone(277.2) + 0.5 * tone(329.6))
                * (0.6 + 0.4 * (t * 0.5).sin());
            let l = 0.45 * kick + 0.25 * hat + pad + 0.15 * n;
            let r = 0.45 * kick + 0.20 * hat + pad * 0.8 + 0.15 * pink.next();
            ([l * 0.8, r * 0.8], false)
        }
        "silence" => ([0.0, 0.0], false),
        "cold" => {
            // Six seconds of silence, 0.4 s of tone, again.
            let k = i % (RATE as usize * 7);
            let on = k >= RATE as usize * 6 && k < RATE as usize * 6 + RATE as usize * 4 / 10;
            let v = if on {
                0.5 * (tone(1000.0) + tone(90.0))
            } else {
                0.0
            };
            ([v, v], k == RATE as usize * 6)
        }
        _ => {
            // 0.3 s of tone, then 0.7 s of quiet noise (never silence).
            let k = i % RATE as usize;
            let on = k < RATE as usize * 3 / 10;
            let v = if on {
                0.5 * (tone(1000.0) + tone(90.0))
            } else {
                0.002 * pink.next()
            };
            ([v, v], k == 0)
        }
    }
}

fn play(pattern: &str, seconds: f32, log: &str) -> Result<(), String> {
    let lib = unsafe { libc::dlopen(c"libpulse-simple.so.0".as_ptr(), libc::RTLD_NOW) };
    if lib.is_null() {
        return Err("libpulse-simple.so.0 missing".into());
    }
    let sym = |n: &std::ffi::CStr| unsafe { libc::dlsym(lib, n.as_ptr()) };
    let (new, write, latency, drain, free) = unsafe {
        (
            std::mem::transmute::<*mut c_void, NewFn>(sym(c"pa_simple_new")),
            std::mem::transmute::<*mut c_void, WriteFn>(sym(c"pa_simple_write")),
            std::mem::transmute::<*mut c_void, LatencyFn>(sym(c"pa_simple_get_latency")),
            std::mem::transmute::<*mut c_void, DrainFn>(sym(c"pa_simple_drain")),
            std::mem::transmute::<*mut c_void, FreeFn>(sym(c"pa_simple_free")),
        )
    };
    let spec = SampleSpec {
        format: 5,
        rate: RATE,
        channels: 2,
    };
    let chunk = (RATE / 200) as usize; // 5 ms
    let attr = BufferAttr {
        maxlength: u32::MAX,
        tlength: (chunk * 4 * 8) as u32,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: u32::MAX,
    };
    let mut err = 0;
    let s = unsafe {
        new(
            std::ptr::null(),
            c"niruauvi-bench".as_ptr(),
            1,
            std::ptr::null(),
            c"test signal".as_ptr(),
            &spec,
            std::ptr::null(),
            &attr,
            &mut err,
        )
    };
    if s.is_null() {
        return Err(format!("cannot open playback (error {err})"));
    }
    let mut f = std::fs::File::create(log).map_err(|e| e.to_string())?;
    let mut pink = Pink {
        b: [0.0; 7],
        rng: Rng(0x9e3779b97f4a7c15),
    };
    let total = (seconds * RATE as f32) as usize;
    let mut buf = vec![0f32; chunk * 2];
    let mut i = 0;
    while i < total {
        let mut onset: Option<usize> = None;
        for k in 0..chunk {
            let (v, start) = sample(pattern, i + k, &mut pink);
            buf[2 * k] = v[0];
            buf[2 * k + 1] = v[1];
            if start {
                onset = Some(k);
            }
        }
        // The stream's latency before the write is how long the first new
        // sample waits; the offset inside the chunk adds to it.
        let lat = unsafe { latency(s, &mut err) };
        let now = monotonic_ns();
        let r = unsafe { write(s, buf.as_ptr() as *const c_void, buf.len() * 4, &mut err) };
        if r < 0 {
            unsafe { free(s) };
            return Err(format!("write failed (error {err})"));
        }
        if let Some(k) = onset {
            let at = now + lat * 1000 + (k as u64 * 1_000_000_000 / RATE as u64);
            let _ = writeln!(f, "{at}");
        }
        i += chunk;
    }
    unsafe {
        drain(s, &mut err);
        free(s);
    }
    Ok(())
}

fn listen(seconds: f32, log: &str, fps: u8, bands: u16) -> Result<(), String> {
    let hello = Hello {
        bands,
        fps,
        stereo: true,
        ..Hello::default()
    };
    let mut c = Client::connect(&hello).map_err(|e| e.to_string())?;
    let mut f = std::io::BufWriter::new(std::fs::File::create(log).map_err(|e| e.to_string())?);
    let until = Instant::now() + Duration::from_secs_f32(seconds);
    while Instant::now() < until {
        let left = until.saturating_duration_since(Instant::now());
        match c.wait(left) {
            Ok(Some(fr)) => {
                let now = monotonic_ns();
                let mx = fr.bands.iter().cloned().fold(0.0, f32::max);
                let _ = writeln!(f, "{now} {} {} {mx:.4}", fr.captured_ns, fr.silent as u8);
            }
            Ok(None) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn cava(bars: usize, seconds: f32, log: &str) -> Result<(), String> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(log).map_err(|e| e.to_string())?);
    let mut stdin = std::io::stdin();
    let mut b = vec![0u8; bars * 2];
    let until = Instant::now() + Duration::from_secs_f32(seconds);
    while Instant::now() < until {
        if stdin.read_exact(&mut b).is_err() {
            break;
        }
        let now = monotonic_ns();
        let mx = b
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .max()
            .unwrap_or(0) as f32
            / 65535.0;
        let _ = writeln!(f, "{now} 0 0 {mx:.4}");
    }
    Ok(())
}

/// Microseconds per picture of every style at W x H (busy music values).
fn render(w: i32, h: i32) -> Result<(), String> {
    use crate::render::{draw, Colors, Pixels, Style, View};
    let c = Colors::from_theme(0x0f0f10, 0xe5e5e5, 0xa8a8a8, 0x5a5a60, 0x2a2a2d);
    let mut p = Pixels::new(w, h);
    let wave: Vec<f32> = (0..320).map(|i| (i as f32 * 0.07).sin() * 0.7).collect();
    for s in Style::ALL {
        let t0 = Instant::now();
        let n = 300;
        for k in 0..n {
            let vals: Vec<f32> = (0..64)
                .map(|i| (0.5 + 0.45 * ((i + k) as f32 * 0.37).sin()).clamp(0.0, 1.0))
                .collect();
            let v = View {
                left: &vals,
                right: &vals,
                peaks_left: &vals,
                peaks_right: &vals,
                wave_left: &wave,
                wave_right: &wave,
                wave_gain: 1.0,
                bass: 0.5,
                dt: 1.0 / 60.0,
                peaks: true,
                scale: 1.0,
            };
            draw(&mut p, s, &v, &c);
        }
        println!(
            "{} {}x{}: {:.0} us per picture",
            s.name(),
            w,
            h,
            t0.elapsed().as_micros() as f64 / n as f64
        );
    }
    Ok(())
}

/// Replay the bar heights of a `NIRUAUVI_FRAMES` trace through the kept
/// picture of the window at W x H: microseconds per picture (mean, p95) and
/// pixels sent per picture.
fn replay(path: &str, style: &str, w: i32, h: i32) -> Result<(), String> {
    use crate::render::{Colors, View};
    use crate::scene::Scene;
    let style = crate::render::Style::parse(style).ok_or("style?")?;
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let c = Colors::from_theme(0x0f0f10, 0xe5e5e5, 0xa8a8a8, 0x5a5a60, 0x2a2a2d);
    let mut sc = Scene::new();
    sc.resize(w, h);
    let mut peaks: Vec<f32> = Vec::new();
    let mut times = Vec::new();
    let mut merge = Vec::new();
    let mut sent = 0u64;
    let (mut raw, mut rawn) = (0u64, 0usize);
    let mut areas = 0usize;
    let mut n = 0u64;
    let wave: Vec<f32> = (0..320).map(|i| (i as f32 * 0.07).sin() * 0.7).collect();
    // NIRUAUVI_PACE_US: wait between pictures as the window does (a cold
    // cache and a slower clock), and copy the damage out as its put does.
    let pace = std::env::var("NIRUAUVI_PACE_US")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let mut shm = vec![0u32; 256 * 1024];
    let cpu = || {
        // SAFETY: plain getrusage into a zeroed struct.
        let mut r: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
        (r.ru_utime.tv_sec + r.ru_stime.tv_sec) as f64
            + (r.ru_utime.tv_usec + r.ru_stime.tv_usec) as f64 * 1e-6
    };
    let (cpu0, wall0) = (cpu(), Instant::now());
    for (k, line) in text.lines().enumerate() {
        let vals: Vec<f32> = line
            .split_whitespace()
            .skip(5)
            .filter_map(|x| x.parse().ok())
            .collect();
        if vals.len() < 2 {
            continue;
        }
        if peaks.len() != vals.len() {
            peaks = vals.clone();
        }
        for (p, v) in peaks.iter_mut().zip(&vals) {
            *p = if *v > *p { *v } else { (*p - 0.004).max(*v) };
        }
        let half = vals.len() / 2;
        let shift = k % 320;
        let wl: Vec<f32> = wave[shift..]
            .iter()
            .chain(&wave[..shift])
            .copied()
            .collect();
        let v = View {
            left: &vals[..half],
            right: &vals[half..],
            peaks_left: &peaks[..half],
            peaks_right: &peaks[half..],
            wave_left: &wl,
            wave_right: &wave,
            wave_gain: 1.0,
            bass: vals[..half / 8].iter().sum::<f32>() / (half / 8).max(1) as f32,
            dt: 1.0 / 60.0,
            peaks: true,
            scale: 1.0,
        };
        let t0 = Instant::now();
        sc.draw(style, &v, &c);
        times.push(t0.elapsed().as_secs_f64() * 1e6);
        merge.push(sc.merge_us);
        raw += sc.raw_px;
        rawn += sc.raw_n;
        sent += sc
            .damage
            .iter()
            .map(|a| ((a.x1 - a.x0) * (a.y1 - a.y0)) as u64)
            .sum::<u64>();
        areas += sc.damage.len();
        n += 1;
        if let Some(us) = pace {
            for a in &sc.damage {
                let aw = (a.x1 - a.x0) as usize;
                let mut o = 0;
                for y in a.y0..a.y1 {
                    if o + aw > shm.len() {
                        o = 0;
                    }
                    let i = y as usize * w as usize + a.x0 as usize;
                    shm[o..o + aw].copy_from_slice(&sc.px.px[i..i + aw]);
                    o += aw;
                }
            }
            std::thread::sleep(std::time::Duration::from_micros(us));
        }
    }
    if pace.is_some() {
        println!(
            "  paced: {:.1} % of a core",
            100.0 * (cpu() - cpu0) / wall0.elapsed().as_secs_f64()
        );
    }
    let n = n.max(1);
    times.sort_by(|a, b| a.total_cmp(b));
    merge.sort_by(|a, b| a.total_cmp(b));
    println!(
        "{} {w}x{h}: {:.0} us mean, p95 {:.0} us (merge p50 {:.0} us), {} pixels and {} rectangles per picture",
        style.name(),
        times.iter().sum::<f64>() / n as f64,
        times[(times.len() * 95 / 100).min(times.len() - 1)],
        merge[merge.len() / 2],
        sent / n,
        areas as u64 / n
    );
    println!(
        "  before merging: {} pixels in {} rectangles",
        raw / n,
        rawn as u64 / n
    );
    Ok(())
}

pub fn main(args: &[String]) -> Result<(), String> {
    let a = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let num = |i: usize, d: f32| a(i).parse::<f32>().unwrap_or(d);
    match a(0) {
        "play" => play(a(1), num(2, 20.0), a(3)),
        "listen" => listen(num(1, 20.0), a(2), num(3, 60.0) as u8, num(4, 64.0) as u16),
        "render" => render(num(1, 900.0) as i32, num(2, 420.0) as i32),
        "replay" => replay(a(1), a(2), num(3, 1920.0) as i32, num(4, 1080.0) as i32),
        "cava" => cava(num(1, 64.0) as usize, num(2, 20.0), a(3)),
        _ => Err("bench play|listen|render|replay|cava ...".into()),
    }
}
