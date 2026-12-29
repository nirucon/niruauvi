//! The terminal: pictures through the kitty graphics protocol where the
//! terminal answers for it (NIRUTERM, kitty), else text: bars in eighths of
//! a cell, the stereo mirror in halves, the scope in braille dots, all in
//! the theme's 24-bit colours. Only changed cells are written, inside a
//! synchronized update, so nothing tears or flickers.

use crate::config::{self, Config};
use crate::engine::{monotonic_ns, Engine};
use crate::render::{mix, Colors, Style};
use crate::scene::{Area, Scene};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

static SIG_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(sig: libc::c_int) {
    let fd = SIG_PIPE.load(Ordering::Relaxed);
    if fd >= 0 {
        let b = sig as u8;
        // SAFETY: write(2) is async-signal-safe.
        unsafe { libc::write(fd, &b as *const u8 as *const libc::c_void, 1) };
    }
}

struct Raw {
    saved: Option<libc::termios>,
}

impl Raw {
    fn enter() -> Raw {
        // SAFETY: termios calls on stdin with valid pointers.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return Raw { saved: None };
            }
            let saved = t;
            libc::cfmakeraw(&mut t);
            // Keep output processing so "\n" still returns the carriage.
            t.c_oflag |= libc::OPOST;
            libc::tcsetattr(0, libc::TCSANOW, &t);
            Raw { saved: Some(saved) }
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if let Some(t) = self.saved {
            // SAFETY: restoring what tcgetattr returned.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Size {
    cols: usize,
    rows: usize,
    xpx: usize,
    ypx: usize,
}

fn size() -> Size {
    // SAFETY: TIOCGWINSZ into a valid winsize.
    let mut w: libc::winsize = unsafe { std::mem::zeroed() };
    unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut w) };
    Size {
        cols: (w.ws_col as usize).max(10),
        rows: (w.ws_row as usize).max(4),
        xpx: w.ws_xpixel as usize,
        ypx: w.ws_ypixel as usize,
    }
}

/// Ask the terminal whether it shows kitty graphics: a query image, then
/// a device attributes request every terminal answers. An "OK" for the
/// image before that answer means yes.
fn kitty_supported() -> bool {
    let mut out = io::stdout();
    let _ = out.write_all(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
    let _ = out.flush();
    let mut got = Vec::new();
    let until = Instant::now() + Duration::from_millis(300);
    let mut stdin = io::stdin();
    while Instant::now() < until {
        let mut p = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        let left = until.saturating_duration_since(Instant::now()).as_millis() as i32;
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut p, 1, left.max(1)) } <= 0 {
            break;
        }
        let mut b = [0u8; 256];
        match stdin.read(&mut b) {
            Ok(n) if n > 0 => got.extend_from_slice(&b[..n]),
            _ => break,
        }
        // The device attributes answer ends with 'c'.
        if got.windows(2).any(|w| w[0] == b'[' && w[1] == b'?')
            && got.iter().rev().any(|b| *b == b'c')
        {
            break;
        }
    }
    let s = String::from_utf8_lossy(&got);
    s.contains("i=31;OK")
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Cell {
    ch: char,
    fg: u32,
}

const BLANK: Cell = Cell { ch: ' ', fg: 0 };
const EIGHTHS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

struct Grid {
    cols: usize,
    rows: usize,
    cells: Vec<Cell>,
}

impl Grid {
    fn new(cols: usize, rows: usize) -> Grid {
        Grid {
            cols,
            rows,
            cells: vec![BLANK; cols * rows],
        }
    }

    fn set(&mut self, x: usize, y: usize, c: Cell) {
        if x < self.cols && y < self.rows {
            self.cells[y * self.cols + x] = c;
        }
    }

    fn clear(&mut self) {
        self.cells.fill(BLANK);
    }
}

/// Resample `v` to `n` values (the max of each span, so peaks survive).
fn resample(v: &[f32], n: usize, out: &mut Vec<f32>) {
    out.clear();
    if v.is_empty() || n == 0 {
        out.resize(n, 0.0);
        return;
    }
    for i in 0..n {
        let a = i * v.len() / n;
        let b = ((i + 1) * v.len() / n).max(a + 1).min(v.len());
        out.push(v[a..b].iter().cloned().fold(0.0, f32::max));
    }
}

fn text_bars(
    g: &mut Grid,
    l: &[f32],
    r: &[f32],
    pl: &[f32],
    pr: &[f32],
    c: &Colors,
    peaks: bool,
    scratch: &mut [Vec<f32>; 2],
) {
    let cols = g.cols;
    let rows = g.rows;
    let n = if cols >= l.len() * 2 {
        l.len()
    } else {
        cols / 2
    }
    .max(1);
    let both: Vec<f32> = l.iter().zip(r).map(|(a, b)| a.max(*b)).collect();
    let pk: Vec<f32> = pl.iter().zip(pr).map(|(a, b)| a.max(*b)).collect();
    resample(&both, n, &mut scratch[0]);
    resample(&pk, n, &mut scratch[1]);
    let slot = cols as f32 / n as f32;
    let width = ((slot * 0.7).round() as usize).max(1);
    let total = rows * 8;
    for i in 0..n {
        let x0 = (i as f32 * slot + (slot - width as f32) * 0.5) as usize;
        let e = (scratch[0][i] * total as f32).round() as usize;
        for row in 0..rows {
            let y = rows - 1 - row;
            let filled = e.saturating_sub(row * 8).min(8);
            if filled == 0 {
                continue;
            }
            let fg = mix(c.low, c.high, (row as f32 + 0.5) / rows as f32);
            for x in x0..x0 + width {
                g.set(
                    x,
                    y,
                    Cell {
                        ch: EIGHTHS[filled],
                        fg,
                    },
                );
            }
        }
        if peaks {
            let p = (scratch[1][i] * total as f32) as usize;
            let prow = p / 8;
            if p > e + 8 && prow < rows {
                for x in x0..x0 + width {
                    g.set(
                        x,
                        rows - 1 - prow,
                        Cell {
                            ch: '▔', fg: c.fg
                        },
                    );
                }
            }
        }
    }
}

fn text_mirror(g: &mut Grid, l: &[f32], r: &[f32], c: &Colors, scratch: &mut [Vec<f32>; 2]) {
    let cols = g.cols;
    let rows = g.rows;
    let half = cols / 2;
    let n = (half / 2).max(1).min(l.len());
    resample(l, n, &mut scratch[0]);
    resample(r, n, &mut scratch[1]);
    let slot = half as f32 / n as f32;
    let mid = rows / 2;
    // Up from the middle in eighths; down in halves (no upper eighths exist).
    let up_rows = mid;
    let down_rows = rows - mid;
    for side in 0..2 {
        for i in 0..n {
            let v = scratch[side][i];
            let off = (i as f32 * slot) as usize;
            let x = if side == 0 {
                half.saturating_sub(off + 1)
            } else {
                half + off
            };
            let e = (v * (up_rows * 8) as f32).round() as usize;
            for row in 0..up_rows {
                let filled = e.saturating_sub(row * 8).min(8);
                if filled > 0 {
                    let fg = mix(c.low, c.high, row as f32 / up_rows as f32);
                    g.set(
                        x,
                        mid - 1 - row,
                        Cell {
                            ch: EIGHTHS[filled],
                            fg,
                        },
                    );
                }
            }
            let d = (v * (down_rows * 2) as f32).round() as usize;
            for row in 0..down_rows {
                let filled = d.saturating_sub(row * 2).min(2);
                if filled > 0 {
                    let fg = mix(c.low, c.high, row as f32 / down_rows as f32);
                    let ch = if filled == 2 { '█' } else { '▀' };
                    g.set(
                        x,
                        mid + row,
                        Cell {
                            ch,
                            fg: mix(fg, c.bg, 0.25),
                        },
                    );
                }
            }
        }
    }
}

fn text_scope(g: &mut Grid, wl: &[f32], wr: &[f32], gain: f32, c: &Colors) {
    let (cols, rows) = (g.cols, g.rows);
    let (dw, dh) = (cols * 2, rows * 4);
    let mut dots = vec![0u8; cols * rows];
    let mut owner = vec![0u8; cols * rows];
    const BIT: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
    for (ch, wave) in [(1u8, wr), (2u8, wl)] {
        if wave.len() < 2 {
            continue;
        }
        let pt = |i: usize| {
            let x = i * (dw - 1) / (wave.len() - 1);
            let y = ((0.5 - wave[i] * gain * 0.45) * (dh - 1) as f32)
                .round()
                .clamp(0.0, (dh - 1) as f32) as usize;
            (x, y)
        };
        let mut prev = pt(0);
        for i in 1..wave.len() {
            let q = pt(i);
            // Every dot between the two points.
            let steps = prev.0.abs_diff(q.0).max(prev.1.abs_diff(q.1)).max(1);
            for s in 0..=steps {
                let x = prev.0 as f32 + (q.0 as f32 - prev.0 as f32) * s as f32 / steps as f32;
                let y = prev.1 as f32 + (q.1 as f32 - prev.1 as f32) * s as f32 / steps as f32;
                let (x, y) = (x.round() as usize, y.round() as usize);
                let k = (y / 4) * cols + x / 2;
                if k < dots.len() {
                    dots[k] |= BIT[x % 2][y % 4];
                    owner[k] = ch;
                }
            }
            prev = q;
        }
    }
    for y in 0..rows {
        for x in 0..cols {
            let k = y * cols + x;
            if dots[k] != 0 {
                let fg = if owner[k] == 2 { c.high } else { c.accent };
                let ch = char::from_u32(0x2800 + dots[k] as u32).unwrap_or(' ');
                g.set(x, y, Cell { ch, fg });
            }
        }
    }
}

fn text_noir(g: &mut Grid, l: &[f32], r: &[f32], c: &Colors, scratch: &mut [Vec<f32>; 2]) {
    // One calm line of braille dots.
    let (cols, rows) = (g.cols, g.rows);
    let both: Vec<f32> = l.iter().zip(r).map(|(a, b)| a.max(*b)).collect();
    resample(&both, cols * 2, &mut scratch[0]);
    let dh = rows * 4;
    let mut dots = vec![0u8; cols * rows];
    const BIT: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
    let mut prev: Option<usize> = None;
    for x in 0..cols * 2 {
        let y = ((1.0 - scratch[0][x] * 0.8 - 0.1) * (dh - 1) as f32) as usize;
        let (a, b) = match prev {
            Some(p) => (p.min(y), p.max(y)),
            None => (y, y),
        };
        for yy in a..=b {
            let k = (yy / 4) * cols + x / 2;
            if k < dots.len() {
                dots[k] |= BIT[x % 2][yy % 4];
            }
        }
        prev = Some(y);
    }
    let fg = mix(c.bg, c.fg, 0.8);
    for k in 0..dots.len() {
        if dots[k] != 0 {
            let ch = char::from_u32(0x2800 + dots[k] as u32).unwrap_or(' ');
            g.set(k % cols, k / cols, Cell { ch, fg });
        }
    }
}

/// Copy the area `a` of a `w` pixels wide picture into the RGB frame.
fn copy_rgb(px: &[u32], w: i32, a: &Area, rgb: &mut [u8]) {
    let (x0, x1) = (a.x0.max(0) as usize, a.x1.min(w).max(0) as usize);
    if x1 <= x0 {
        return;
    }
    let w = w as usize;
    for y in a.y0.max(0) as usize..a.y1.max(0) as usize {
        let (Some(src), Some(dst)) = (
            px.get(y * w + x0..y * w + x1),
            rgb.get_mut((y * w + x0) * 3..(y * w + x1) * 3),
        ) else {
            break;
        };
        for (d, p) in dst.chunks_exact_mut(3).zip(src) {
            d.copy_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
        }
    }
}

/// The frames for the terminal: four files in memory used in turn and
/// written over in place (t=f, which the terminal reads and leaves). A new
/// file per frame (t=t, deleted by the terminal) made the kernel allocate
/// and clear its memory every frame: 1 to 3 ms of the frame. They are
/// removed when NIRUAUVI ends.
struct Frames {
    dir: std::path::PathBuf,
    files: Vec<Option<(String, std::fs::File)>>,
    next: usize,
}

impl Frames {
    fn new() -> Frames {
        // Memory, not disk: the user's runtime folder (private, a tmpfs),
        // else /dev/shm. (Terminals may refuse to read files under /dev.)
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .filter(|d| d.is_absolute() && d.is_dir())
            .or_else(|| Some(std::path::PathBuf::from("/dev/shm")).filter(|d| d.is_dir()))
            .unwrap_or_else(std::env::temp_dir);
        Frames {
            dir,
            files: (0..4).map(|_| None).collect(),
            next: 0,
        }
    }

    /// Write `data` into the next file; its path, or None on an error.
    fn write(&mut self, data: &[u8]) -> Option<String> {
        use std::os::unix::fs::{FileExt, OpenOptionsExt};
        let k = self.next;
        self.next = (k + 1) % self.files.len();
        if self.files[k].is_none() {
            // The name holds the protocol's marker, as kitty's own files do.
            let path = self.dir.join(format!(
                "niruauvi-tty-graphics-protocol-{}-{k}.rgb",
                std::process::id()
            ));
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)
                .ok()?;
            self.files[k] = Some((path.to_string_lossy().into_owned(), file));
        }
        let (path, file) = self.files[k].as_ref()?;
        if file.metadata().ok()?.len() != data.len() as u64 {
            file.set_len(data.len() as u64).ok()?;
        }
        file.write_all_at(data, 0).ok()?;
        Some(path.clone())
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        for (path, _) in self.files.iter().flatten() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// At most this many pixels per picture: about full HD, which the window
/// draws at 60 frames a second in a few percent of a core. A larger
/// terminal gets the same picture enlarged (smoothly, by the terminal).
const MAX_PIXELS: usize = 1920 * 1080;

/// The picture for the kitty graphics protocol: the terminal's own pixel
/// size (sharp in every window), scaled down to `MAX_PIXELS` when larger,
/// and the drawing scale that keeps lines and gaps as thick on screen as in
/// the window. The terminal stretches it to exactly its columns and rows.
fn picture_size(sz: Size) -> (i32, i32, f32) {
    let (pw, ph) = if sz.xpx > 0 && sz.ypx > 0 {
        (sz.xpx, sz.ypx)
    } else {
        // A terminal that does not tell its pixel size: typical cells.
        (sz.cols * 9, sz.rows * 18)
    };
    let k = (MAX_PIXELS as f32 / (pw * ph).max(1) as f32)
        .sqrt()
        .min(1.0);
    let w = ((pw as f32 * k) as i32).max(32);
    let h = ((ph as f32 * k) as i32).max(16);
    (w, h, (w as f32 / pw as f32).max(0.5))
}

fn base64(data: &[u8], out: &mut String) {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
}

pub fn run(cfg: &Config) -> Result<(), String> {
    let mut stdout = io::stdout();
    let raw = Raw::enter();
    let kitty = match cfg.terminal.as_str() {
        "kitty" => true,
        "text" => false,
        _ => kitty_supported(),
    };
    // Pictures go at the configured rate too (60 by default): a frame is one
    // small file and NIRUTERM draws it straight onto its window.
    let cfg = cfg.clone();
    let mut engine = Engine::new(&cfg, cfg.style);
    let mut p = [0i32; 2];
    // SAFETY: pipe2 into a valid array; handlers only write one byte.
    unsafe {
        libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK);
        SIG_PIPE.store(p[1], Ordering::Relaxed);
        for s in [libc::SIGWINCH, libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::signal(s, on_signal as *const () as libc::sighandler_t);
        }
    }
    let theme = nirukit::theme::load(None);
    let tp = &theme.palette;
    let colors = Colors::from_theme(tp.background, tp.foreground, tp.muted, tp.accent, tp.border);
    let _ = stdout.write_all(b"\x1b[?1049h\x1b[?25l\x1b[2J");
    let _ = stdout.flush();
    let mut sz = size();
    let mut grid = Grid::new(sz.cols, sz.rows);
    let mut shown = Grid::new(sz.cols, sz.rows);
    let mut first = true;
    // The picture is kept between frames: only what moved is drawn and
    // copied into the RGB frame (as the window does).
    let mut scene = Scene::new();
    let mut rgb: Vec<u8> = Vec::new();
    let mut out = String::with_capacity(64 * 1024);
    let mut scratch: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
    let mut frames = Frames::new();
    let mut quit = false;
    let mut redraw = true;
    while !quit {
        if redraw {
            redraw = false;
            let started = monotonic_ns();
            let moving = engine.step();
            let view = engine.view(1.0);
            let (mut glowing, mut send) = (false, false);
            out.clear();
            out.push_str("\x1b[?2026h");
            if kitty {
                let (w, h, scale) = picture_size(sz);
                let resized = (scene.px.w, scene.px.h) != (w, h);
                if resized {
                    scene.resize(w, h);
                }
                let v = crate::render::View {
                    scale: scale * nirukit::look::scale(),
                    ..view
                };
                glowing = scene.draw(engine.style, &v, &colors);
                let all = [Area {
                    x0: 0,
                    y0: 0,
                    x1: w,
                    y1: h,
                }];
                let damage: &[Area] = if resized { &all } else { &scene.damage };
                rgb.resize((w * h) as usize * 3, 0);
                for a in damage {
                    copy_rgb(&scene.px.px, w, a, &mut rgb);
                }
                send = first || !damage.is_empty();
            }
            if kitty && send {
                let (w, h) = (scene.px.w, scene.px.h);
                if let Some(path) = frames.write(&rgb) {
                    let mut b64 = String::new();
                    base64(path.as_bytes(), &mut b64);
                    out.push_str(&format!(
                        "\x1b[H\x1b_Ga=T,f=24,t=f,s={w},v={h},i=7,p=1,c={},r={},q=2,C=1;{b64}\x1b\\",
                        sz.cols, sz.rows
                    ));
                    first = false;
                }
            } else if !kitty {
                grid.clear();
                match engine.style {
                    Style::Bars | Style::Radial => text_bars(
                        &mut grid,
                        view.left,
                        view.right,
                        view.peaks_left,
                        view.peaks_right,
                        &colors,
                        view.peaks,
                        &mut scratch,
                    ),
                    Style::Mirror => {
                        text_mirror(&mut grid, view.left, view.right, &colors, &mut scratch)
                    }
                    Style::Scope => text_scope(
                        &mut grid,
                        view.wave_left,
                        view.wave_right,
                        view.wave_gain,
                        &colors,
                    ),
                    Style::Noir => {
                        text_noir(&mut grid, view.left, view.right, &colors, &mut scratch)
                    }
                }
                let mut fg = u32::MAX;
                for y in 0..grid.rows {
                    let mut at: Option<usize> = None;
                    for x in 0..grid.cols {
                        let c = grid.cells[y * grid.cols + x];
                        if !first && c == shown.cells[y * grid.cols + x] {
                            continue;
                        }
                        if at != Some(x) {
                            out.push_str(&format!("\x1b[{};{}H", y + 1, x + 1));
                        }
                        if c.ch != ' ' && c.fg != fg {
                            fg = c.fg;
                            out.push_str(&format!(
                                "\x1b[38;2;{};{};{}m",
                                (fg >> 16) & 0xff,
                                (fg >> 8) & 0xff,
                                fg & 0xff
                            ));
                        }
                        out.push(c.ch);
                        at = Some(x + 1);
                    }
                }
                std::mem::swap(&mut grid, &mut shown);
                first = false;
            }
            if let Some(s) = engine.status.as_ref() {
                out.push_str(&format!("\x1b[{};1H\x1b[0m{}\x1b[K", sz.rows, s));
                first = true;
            }
            out.push_str("\x1b[?2026l");
            let _ = stdout.write_all(out.as_bytes());
            let _ = stdout.flush();
            engine.schedule(moving || glowing);
            engine.traced(started, monotonic_ns());
        }
        let mut fds = vec![
            libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: p[0],
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: engine.wake_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let timeout = engine
            .next_tick()
            .map(|t| t.saturating_duration_since(Instant::now()).as_millis() as i32 + 1)
            .unwrap_or(-1);
        // SAFETY: valid pollfd array.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if fds[1].revents != 0 {
            let mut b = [0u8; 16];
            // SAFETY: reading our pipe.
            let n = unsafe { libc::read(p[0], b.as_mut_ptr() as *mut libc::c_void, 16) };
            for s in &b[..n.max(0) as usize] {
                if *s as i32 == libc::SIGWINCH {
                    sz = size();
                    grid = Grid::new(sz.cols, sz.rows);
                    shown = Grid::new(sz.cols, sz.rows);
                    first = true;
                    let _ = stdout.write_all(b"\x1b[2J");
                    redraw = true;
                } else {
                    quit = true;
                }
            }
        }
        if fds[0].revents != 0 {
            let mut b = [0u8; 64];
            let n = io::stdin().read(&mut b).unwrap_or(0);
            if n == 0 && fds[0].revents & libc::POLLHUP != 0 {
                quit = true;
            }
            let mut i = 0;
            while i < n {
                let k = b[i];
                i += 1;
                let style = match k {
                    b'q' | 3 => {
                        quit = true;
                        None
                    }
                    0x1b if i >= n => {
                        quit = true;
                        None
                    }
                    0x1b => {
                        // An arrow key: ESC [ C / ESC [ D.
                        let s = match b.get(i + 1) {
                            Some(b'C') => Some(engine.style.next()),
                            Some(b'D') => Some(engine.style.prev()),
                            _ => None,
                        };
                        i = n;
                        s
                    }
                    b's' | b'\t' => Some(engine.style.next()),
                    b'S' => Some(engine.style.prev()),
                    b'1'..=b'5' => Some(Style::ALL[(k - b'1') as usize]),
                    b'c' => {
                        engine.peaks = !engine.peaks;
                        redraw = true;
                        None
                    }
                    _ => None,
                };
                if let Some(s) = style {
                    engine.set_style(s);
                    config::remember(s);
                    first = true;
                    let _ = stdout.write_all(b"\x1b[2J");
                    redraw = true;
                }
            }
        }
        if fds[2].revents != 0 && engine.woke() {
            redraw = true;
        }
        if engine.next_tick().is_some_and(|t| Instant::now() >= t) {
            engine.tick();
            redraw = true;
        }
    }
    let mut tail = String::from("\x1b[0m\x1b[?25h");
    if kitty {
        tail.push_str("\x1b_Ga=d,d=I,i=7,q=2\x1b\\");
    }
    tail.push_str("\x1b[?1049l");
    let _ = stdout.write_all(tail.as_bytes());
    let _ = stdout.flush();
    drop(raw);
    let _ = stdout.as_raw_fd();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors() -> Colors {
        Colors::from_theme(0x0f0f10, 0xe5e5e5, 0xa8a8a8, 0x5a5a60, 0x2a2a2d)
    }

    #[test]
    fn bars_use_eighths() {
        let mut g = Grid::new(20, 4);
        let mut s = [Vec::new(), Vec::new()];
        let v = vec![1.0, 0.5, 0.0625, 0.0, 0.25, 0.75, 1.0, 0.1, 0.3, 0.9];
        text_bars(&mut g, &v, &v, &v, &v, &colors(), true, &mut s);
        assert_eq!(g.cells[3 * 20].ch, '█');
        assert!(g.cells.iter().any(|c| EIGHTHS[1..8].contains(&c.ch)));
    }

    #[test]
    fn the_scope_draws_braille() {
        let mut g = Grid::new(40, 8);
        let w: Vec<f32> = (0..128).map(|i| (i as f32 * 0.2).sin()).collect();
        text_scope(&mut g, &w, &w, 1.0, &colors());
        let n = g
            .cells
            .iter()
            .filter(|c| ('\u{2800}'..='\u{28ff}').contains(&c.ch))
            .count();
        assert!(n > 40, "{n}");
    }

    #[test]
    fn base64_matches_the_standard() {
        let mut s = String::new();
        base64(b"/tmp/x", &mut s);
        assert_eq!(s, "L3RtcC94");
        s.clear();
        base64(b"ab", &mut s);
        assert_eq!(s, "YWI=");
    }

    fn sized(cols: usize, rows: usize, xpx: usize, ypx: usize) -> Size {
        Size {
            cols,
            rows,
            xpx,
            ypx,
        }
    }

    #[test]
    fn the_picture_has_the_terminals_pixels_up_to_full_hd() {
        // A normal window: its own pixels, drawn at the window's scale.
        assert_eq!(picture_size(sized(100, 30, 900, 540)), (900, 540, 1.0));
        // A 3440x1440 window: about full HD with the same shape, and thinner
        // lines in the picture so they are as thick on screen.
        let (w, h, s) = picture_size(sized(382, 80, 3440, 1440));
        assert!(w * h <= (MAX_PIXELS as i32), "{w}x{h}");
        assert!(w * h > (MAX_PIXELS as i32) * 9 / 10, "{w}x{h}");
        assert!(((w as f32 / h as f32) - 3440.0 / 1440.0).abs() < 0.01);
        assert!((s - w as f32 / 3440.0).abs() < 0.001, "{s}");
        // No pixel size from the terminal: typical cells.
        assert_eq!(picture_size(sized(80, 24, 0, 0)), (720, 432, 1.0));
    }

    #[test]
    fn only_the_damaged_area_is_copied_into_the_rgb_frame() {
        let px = vec![0x112233u32; 4 * 3];
        let mut rgb = vec![0u8; 4 * 3 * 3];
        let a = Area {
            x0: 1,
            y0: 1,
            x1: 3,
            y1: 9,
        };
        copy_rgb(&px, 4, &a, &mut rgb);
        let lit: Vec<usize> = (0..12).filter(|i| rgb[i * 3] != 0).collect();
        assert_eq!(lit, vec![5, 6, 9, 10]);
        assert_eq!(&rgb[15..18], &[0x11, 0x22, 0x33]);
    }

    #[test]
    fn frames_are_written_in_place_in_turn_and_removed_at_the_end() {
        let mut f = Frames::new();
        f.dir = std::env::temp_dir();
        let a = f.write(&[1, 2, 3]).unwrap();
        let paths: Vec<String> = (0..3).map(|_| f.write(&[4; 6]).unwrap()).collect();
        assert!(!paths.contains(&a));
        // The fifth frame goes into the first file again, at its new size.
        assert_eq!(f.write(&[9; 6]).unwrap(), a);
        assert_eq!(std::fs::read(&a).unwrap(), vec![9; 6]);
        assert!(a.contains("tty-graphics-protocol"));
        drop(f);
        assert!(!std::path::Path::new(&a).exists());
        assert!(paths.iter().all(|p| !std::path::Path::new(p).exists()));
    }

    #[test]
    fn resample_keeps_peaks() {
        let mut o = Vec::new();
        resample(&[0.0, 1.0, 0.0, 0.0], 2, &mut o);
        assert_eq!(o, vec![1.0, 0.0]);
    }
}
