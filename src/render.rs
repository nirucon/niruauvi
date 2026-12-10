//! The CPU renderer: every style draws into a 0x00RRGGBB picture with
//! anti-aliased edges, gradients and soft light, the same picture for the X11
//! window and the kitty graphics protocol. No GPU, no allocation per frame.

use std::f32::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Bars,
    Mirror,
    Scope,
    Radial,
    Noir,
}

impl Style {
    pub const ALL: [Style; 5] = [
        Style::Bars,
        Style::Mirror,
        Style::Scope,
        Style::Radial,
        Style::Noir,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Style::Bars => "bars",
            Style::Mirror => "mirror",
            Style::Scope => "scope",
            Style::Radial => "radial",
            Style::Noir => "noir",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Style::Bars => "Bars",
            Style::Mirror => "Stereo mirror",
            Style::Scope => "Scope",
            Style::Radial => "Radial",
            Style::Noir => "Noir",
        }
    }

    pub fn parse(s: &str) -> Option<Style> {
        Style::ALL.iter().copied().find(|x| {
            x.name() == s
                || (s == "wave" && *x == Style::Scope)
                || (s == "stereo" && *x == Style::Mirror)
        })
    }

    pub fn next(self) -> Style {
        let i = Style::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Style::ALL[(i + 1) % Style::ALL.len()]
    }

    pub fn prev(self) -> Style {
        let i = Style::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Style::ALL[(i + Style::ALL.len() - 1) % Style::ALL.len()]
    }

    /// The style draws the waveform.
    pub fn wants_wave(self) -> bool {
        self == Style::Scope
    }

    /// Calm motion (slow attack, soft fall).
    pub fn calm(self) -> bool {
        self == Style::Noir
    }
}

/// The colours a style uses, from the NIRUX theme.
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    pub bg: u32,
    pub fg: u32,
    pub muted: u32,
    pub accent: u32,
    pub border: u32,
    /// Bottom and top of the bar gradient.
    pub low: u32,
    pub high: u32,
}

pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |s: u32| {
        let x = ((a >> s) & 0xff) as f32;
        let y = ((b >> s) & 0xff) as f32;
        ((x + (y - x) * t).round() as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// `d` toward `c` by `a` (0..=256), in integers.
#[inline(always)]
pub fn blend_px(d: u32, c: u32, a: u32) -> u32 {
    let na = 256 - a;
    let rb = (((d & 0xff00ff) * na + (c & 0xff00ff) * a) >> 8) & 0xff00ff;
    let g = (((d & 0x00ff00) * na + (c & 0x00ff00) * a) >> 8) & 0x00ff00;
    rb | g
}

fn luma(c: u32) -> f32 {
    let r = ((c >> 16) & 0xff) as f32;
    let g = ((c >> 8) & 0xff) as f32;
    let b = (c & 0xff) as f32;
    (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0
}

fn saturation(c: u32) -> f32 {
    let r = ((c >> 16) & 0xff) as f32;
    let g = ((c >> 8) & 0xff) as f32;
    let b = (c & 0xff) as f32;
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    if mx <= 0.0 {
        0.0
    } else {
        (mx - mn) / mx
    }
}

impl Colors {
    /// From theme colours. A grey accent (Noir) gives a silver gradient; a
    /// coloured accent runs from the accent to a light tint of it.
    pub fn from_theme(bg: u32, fg: u32, muted: u32, accent: u32, border: u32) -> Colors {
        let light_theme = luma(bg) > 0.5;
        let accent = if (luma(accent) - luma(bg)).abs() < 0.12 {
            // Too close to the background to read: lift it toward the text.
            mix(accent, fg, 0.45)
        } else {
            accent
        };
        let (low, high) = if saturation(accent) < 0.12 {
            (mix(bg, muted, 0.55), fg)
        } else if light_theme {
            (mix(accent, bg, 0.25), mix(accent, fg, 0.45))
        } else {
            (mix(accent, bg, 0.2), mix(accent, 0xffffff, 0.55))
        };
        Colors {
            bg,
            fg,
            muted,
            accent,
            border,
            low,
            high,
        }
    }
}

/// What a frame shows: displayed heights (0..1) and peaks per channel, the
/// scope samples and the levels.
#[derive(Default, Clone, Copy)]
pub struct View<'a> {
    pub left: &'a [f32],
    pub right: &'a [f32],
    pub peaks_left: &'a [f32],
    pub peaks_right: &'a [f32],
    pub wave_left: &'a [f32],
    pub wave_right: &'a [f32],
    /// Scope gain (1 = full scale fills the height).
    pub wave_gain: f32,
    /// Bass energy 0..1 (the radial centre breathes with it).
    pub bass: f32,
    /// Seconds since the last picture (persistence).
    pub dt: f32,
    pub peaks: bool,
    pub scale: f32,
}

pub struct Pixels {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
    /// Scratch for curves (one value per column).
    col: Vec<f32>,
    col2: Vec<f32>,
    col3: Vec<f32>,
    lut: Vec<u32>,
}

impl Pixels {
    pub fn new(w: i32, h: i32) -> Pixels {
        let mut p = Pixels {
            w: 0,
            h: 0,
            px: Vec::new(),
            col: Vec::new(),
            col2: Vec::new(),
            col3: Vec::new(),
            lut: Vec::new(),
        };
        p.resize(w, h);
        p
    }

    pub fn resize(&mut self, w: i32, h: i32) {
        let (w, h) = (w.max(1), h.max(1));
        if (w, h) != (self.w, self.h) {
            self.w = w;
            self.h = h;
            self.px = vec![0; (w * h) as usize];
        }
    }

    pub fn clear(&mut self, c: u32) {
        self.px.fill(c);
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, c: u32, a: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || a <= 0.0 {
            return;
        }
        let i = (y * self.w + x) as usize;
        self.px[i] = if a >= 1.0 {
            c
        } else {
            blend_px(self.px[i], c, (a * 256.0) as u32)
        };
    }

    /// Brighten (additive light, clipped): soft glow that never darkens.
    #[inline]
    fn add(&mut self, x: i32, y: i32, c: u32, a: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || a <= 0.0 {
            return;
        }
        let i = (y * self.w + x) as usize;
        let d = self.px[i];
        let k = (a.min(1.0) * 256.0) as u32;
        let add = |s: u32| ((((d >> s) & 0xff) + ((((c >> s) & 0xff) * k) >> 8)).min(255)) << s;
        self.px[i] = add(16) | add(8) | add(0);
    }

    /// Fade toward `c` by `k` (0 keeps, 1 replaces): the scope's phosphor.
    pub fn fade(&mut self, c: u32, k: f32) {
        if k >= 0.999 {
            self.clear(c);
            return;
        }
        let k = (k * 256.0) as u32;
        for p in self.px.iter_mut() {
            *p = blend_px(*p, c, k);
        }
    }

    /// A vertical span of column `x` from `y0` (top) to `y1`, with
    /// fractional ends, coloured by `color(row)`, at opacity `a`. Inner rows
    /// are written without float work: the hot loop of every bar style.
    #[inline]
    fn vspan(&mut self, x: i32, y0: f32, y1: f32, a: f32, color: impl Fn(i32) -> u32) {
        if x < 0 || x >= self.w || y1 <= y0 || a <= 0.0 {
            return;
        }
        let top = y0.max(0.0);
        let bot = y1.min(self.h as f32);
        if bot <= top {
            return;
        }
        let ti = top.floor() as i32;
        let bi = (bot.ceil() as i32).min(self.h);
        let ai = (a.min(1.0) * 256.0) as u32;
        let w = self.w as usize;
        for y in ti..bi {
            let cov = ((y + 1) as f32).min(bot) - (y as f32).max(top);
            if cov <= 0.0 {
                continue;
            }
            let i = y as usize * w + x as usize;
            let k = if cov >= 1.0 {
                ai
            } else {
                (cov * ai as f32) as u32
            };
            let c = color(y);
            self.px[i] = if k >= 256 {
                c
            } else {
                blend_px(self.px[i], c, k)
            };
        }
    }

    /// A vertical gradient span from `c0` at `y0` to `c1` at `y1`.
    fn vgrad(&mut self, x: i32, y0: f32, y1: f32, a: f32, c0: u32, c1: u32) {
        let span = (y1 - y0).max(1.0);
        self.vspan(x, y0, y1, a, |y| {
            let t = ((y as f32 + 0.5 - y0) / span).clamp(0.0, 1.0);
            blend_px(c0, c1, (t * 256.0) as u32)
        });
    }

    /// An anti-aliased line with round caps, `w` pixels wide.
    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), w: f32, c: u32, alpha: f32, glow: bool) {
        let hw = (w * 0.5).max(0.35);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let inv_len2 = 1.0 / len2;
        let inner = (hw - 0.5).max(0.0);
        let inner2 = inner * inner;
        let outer2 = (hw + 0.5) * (hw + 0.5);
        let ymin = (a.1.min(b.1) - hw - 1.0).floor().max(0.0) as i32;
        let ymax = (a.1.max(b.1) + hw + 1.0).ceil().min(self.h as f32 - 1.0) as i32;
        for y in ymin..=ymax {
            let py = y as f32 + 0.5;
            // The part of the segment within reach of this row.
            let (t0, t1) = if dy.abs() < 1e-4 {
                (0.0, 1.0)
            } else {
                let ta = (py - hw - 1.0 - a.1) / dy;
                let tb = (py + hw + 1.0 - a.1) / dy;
                (ta.min(tb).max(0.0), ta.max(tb).min(1.0))
            };
            if t0 > t1 {
                continue;
            }
            let xa = a.0 + dx * t0;
            let xb = a.0 + dx * t1;
            let x0 = (xa.min(xb) - hw - 1.0).floor().max(0.0) as i32;
            let x1 = (xa.max(xb) + hw + 1.0).ceil().min(self.w as f32 - 1.0) as i32;
            for x in x0..=x1 {
                let px = x as f32 + 0.5;
                let t = (((px - a.0) * dx + (py - a.1) * dy) * inv_len2).clamp(0.0, 1.0);
                let (qx, qy) = (a.0 + dx * t - px, a.1 + dy * t - py);
                let d2 = qx * qx + qy * qy;
                // Inside and outside without a square root; only the
                // one-pixel rim is anti-aliased exactly.
                let cov = if d2 <= inner2 {
                    1.0
                } else if d2 >= outer2 {
                    continue;
                } else {
                    (hw + 0.5 - d2.sqrt()).clamp(0.0, 1.0)
                };
                if cov > 0.0 {
                    if glow {
                        self.add(x, y, c, alpha * cov);
                    } else {
                        self.blend(x, y, c, alpha * cov);
                    }
                }
            }
        }
    }

    /// A filled disc with an anti-aliased edge.
    fn disc(&mut self, cx: f32, cy: f32, r: f32, c: u32, a: f32) {
        let y0 = (cy - r - 1.0).floor().max(0.0) as i32;
        let y1 = (cy + r + 1.0).ceil().min(self.h as f32 - 1.0) as i32;
        for y in y0..=y1 {
            let dy = y as f32 + 0.5 - cy;
            if dy.abs() > r + 1.0 {
                continue;
            }
            let half = (r * r - dy * dy).max(0.0).sqrt();
            // The inside of the row at once, the rim pixel by pixel.
            let inner = (r - 0.5).max(0.0);
            let ih = (inner * inner - dy * dy).max(0.0).sqrt();
            let (fx0, fx1) = ((cx - ih).ceil() as i32, (cx + ih).floor() as i32 - 1);
            let ai = (a.min(1.0) * 256.0) as u32;
            let x0 = (cx - half - 1.0).floor().max(0.0) as i32;
            let x1 = (cx + half + 1.0).ceil().min(self.w as f32 - 1.0) as i32;
            for x in x0..=x1 {
                if x >= fx0 && x <= fx1 && ih > 0.0 {
                    let i = (y * self.w + x) as usize;
                    self.px[i] = blend_px(self.px[i], c, ai);
                    continue;
                }
                let dx = x as f32 + 0.5 - cx;
                let d = (dx * dx + dy * dy).sqrt();
                let cov = (r + 0.5 - d).clamp(0.0, 1.0);
                self.blend(x, y, c, a * cov);
            }
        }
    }

    /// A ring (circle outline) of width `w`.
    fn ring(&mut self, cx: f32, cy: f32, r: f32, w: f32, c: u32, a: f32) {
        let n = ((2.0 * PI * r) / 6.0).clamp(24.0, 360.0) as usize;
        let mut prev = (cx + r, cy);
        for i in 1..=n {
            let t = 2.0 * PI * i as f32 / n as f32;
            let p = (cx + r * t.cos(), cy + r * t.sin());
            self.line(prev, p, w, c, a, false);
            prev = p;
        }
    }
}

/// Catmull-Rom through `v` (evenly spaced over `w` columns) into `out`.
fn curve(v: &[f32], w: usize, out: &mut Vec<f32>) {
    out.clear();
    let n = v.len();
    if n == 0 {
        out.resize(w, 0.0);
        return;
    }
    if n == 1 {
        out.resize(w, v[0]);
        return;
    }
    let at = |i: isize| v[i.clamp(0, n as isize - 1) as usize];
    for x in 0..w {
        let f = (x as f32 + 0.5) / w as f32 * (n - 1) as f32;
        let i = f.floor() as isize;
        let t = f - i as f32;
        let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
        let t2 = t * t;
        let t3 = t2 * t;
        let y = 0.5
            * ((2.0 * p1)
                + (-p0 + p2) * t
                + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
                + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3);
        out.push(y.clamp(0.0, 1.0));
    }
}

fn combined(l: &[f32], r: &[f32], i: usize) -> f32 {
    let a = l.get(i).copied().unwrap_or(0.0);
    let b = r.get(i).copied().unwrap_or(a);
    a.max(b)
}

/// Draw `style` over the whole picture.
pub fn draw(p: &mut Pixels, style: Style, v: &View, c: &Colors) {
    match style {
        Style::Scope => {
            // Phosphor: the previous picture fades instead of vanishing.
            let k = 1.0 - (-v.dt.max(0.001) / 0.045).exp();
            p.fade(c.bg, k);
            scope(p, v, c);
        }
        _ => {
            p.clear(c.bg);
            match style {
                Style::Bars => bars(p, v, c),
                Style::Mirror => mirror(p, v, c),
                Style::Radial => radial(p, v, c),
                Style::Noir => noir(p, v, c),
                Style::Scope => {}
            }
        }
    }
}

fn bars(p: &mut Pixels, v: &View, c: &Colors) {
    let n = v.left.len().max(1);
    let (w, h) = (p.w as f32, p.h as f32);
    let margin = (w * 0.03).max(4.0 * v.scale);
    let top = h * 0.06;
    let base = h * 0.80;
    let area = base - top;
    let slot = (w - 2.0 * margin) / n as f32;
    let bw = (slot * 0.72).max(1.0);
    let radius = (bw * 0.5).min(6.0 * v.scale);
    let mut lut = std::mem::take(&mut p.lut);
    lut.clear();
    lut.extend((0..p.h).map(|y| {
        mix(
            c.low,
            c.high,
            ((base - y as f32 - 0.5) / area).clamp(0.0, 1.0).powf(0.9),
        )
    }));
    let refl = mix(c.bg, mix(c.low, c.high, 0.3), 0.5);
    for i in 0..n {
        let x0 = margin + slot * i as f32 + (slot - bw) * 0.5;
        let x1 = x0 + bw;
        let hgt = combined(v.left, v.right, i) * area;
        if hgt < 0.5 {
            continue;
        }
        let y_top = base - hgt;
        for x in x0.floor() as i32..x1.ceil() as i32 {
            let cov = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
            if cov <= 0.0 {
                continue;
            }
            // Rounded top: a circle profile over the bar's width.
            let dx = (x as f32 + 0.5 - (x0 + x1) * 0.5).abs();
            let r = radius.min(hgt * 0.5);
            let cap = if dx > bw * 0.5 - r {
                let e = dx - (bw * 0.5 - r);
                r - (r * r - e * e).max(0.0).sqrt()
            } else {
                0.0
            };
            p.vspan(x, y_top + cap, base, cov, |y| lut[y as usize]);
            // The reflection on the floor, fading out.
            let rh = hgt * 0.32;
            for k in 0..(rh.ceil() as i32) {
                let y = base + 2.0 * v.scale + k as f32;
                let a = 0.30 * (1.0 - k as f32 / rh.max(1.0)).powi(2) * cov;
                p.blend(x, y as i32, refl, a);
            }
        }
        if v.peaks {
            let pk = combined(v.peaks_left, v.peaks_right, i) * area;
            if pk > hgt + 2.0 * v.scale {
                let y = base - pk;
                let t = (1.6 * v.scale).max(1.0);
                for x in x0.floor() as i32..x1.ceil() as i32 {
                    let cov = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
                    p.vspan(x, y - t, y, cov * 0.85, |_| c.fg);
                }
            }
        }
    }
    p.lut = lut;
    // The floor line.
    for x in margin as i32..(w - margin) as i32 {
        p.blend(x, (base + v.scale) as i32, c.border, 0.6);
    }
}

fn mirror(p: &mut Pixels, v: &View, c: &Colors) {
    // Bass in the middle, the left channel to the left, the right channel to
    // the right; each bar grows up and down from the centre line.
    let n = v.left.len().max(1);
    let (w, h) = (p.w as f32, p.h as f32);
    let margin = (w * 0.02).max(4.0 * v.scale);
    let mid = h * 0.5;
    let reach = h * 0.44;
    let half = (w - 2.0 * margin) * 0.5;
    let slot = half / n as f32;
    let bw = (slot * 0.66).max(1.0);
    let cx = w * 0.5;
    let mut lut = std::mem::take(&mut p.lut);
    lut.clear();
    lut.extend((0..p.h).map(|y| {
        mix(
            c.low,
            c.high,
            ((y as f32 + 0.5 - mid).abs() / reach)
                .clamp(0.0, 1.0)
                .powf(0.8),
        )
    }));
    for side in 0..2 {
        let vals = if side == 0 { v.left } else { v.right };
        let peaks = if side == 0 {
            v.peaks_left
        } else {
            v.peaks_right
        };
        for i in 0..n {
            let val = vals.get(i).copied().unwrap_or(0.0);
            let off = slot * i as f32 + (slot - bw) * 0.5;
            let (x0, x1) = if side == 0 {
                (cx - off - bw, cx - off)
            } else {
                (cx + off, cx + off + bw)
            };
            let e = val * reach;
            if e >= 0.5 {
                for x in x0.floor() as i32..x1.ceil() as i32 {
                    let cov = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
                    if cov <= 0.0 {
                        continue;
                    }
                    p.vspan(x, mid - e, mid + e, cov, |y| lut[y as usize]);
                }
            }
            if v.peaks {
                let pk = peaks.get(i).copied().unwrap_or(0.0) * reach;
                if pk > e + 2.0 * v.scale {
                    let t = (1.4 * v.scale).max(1.0);
                    for x in x0.floor() as i32..x1.ceil() as i32 {
                        let cov = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
                        p.vspan(x, mid - pk - t, mid - pk, cov * 0.7, |_| c.fg);
                        p.vspan(x, mid + pk, mid + pk + t, cov * 0.7, |_| c.fg);
                    }
                }
            }
        }
    }
    p.lut = lut;
    // A hairline through the centre.
    for x in margin as i32..(w - margin) as i32 {
        p.blend(x, mid as i32, c.border, 0.5);
    }
}

fn scope(p: &mut Pixels, v: &View, c: &Colors) {
    let (w, h) = (p.w as f32, p.h as f32);
    let margin = (w * 0.03).max(4.0 * v.scale);
    let mid = h * 0.5;
    let amp = h * 0.40 * v.wave_gain;
    let core = (1.6 * v.scale).max(1.0);
    for (wave, col) in [(v.wave_right, c.accent), (v.wave_left, c.high)] {
        let n = wave.len();
        if n < 2 {
            continue;
        }
        let step = (w - 2.0 * margin) / (n - 1) as f32;
        let pt = |i: usize| {
            (
                margin + step * i as f32,
                mid - wave[i].clamp(-1.2, 1.2) * amp,
            )
        };
        let mut prev = pt(0);
        for i in 1..n {
            let q = pt(i);
            // Light first (additive), then the trace.
            p.line(prev, q, core * 4.0, col, 0.10, true);
            p.line(prev, q, core, col, 0.95, false);
            prev = q;
        }
    }
}

fn radial(p: &mut Pixels, v: &View, c: &Colors) {
    let n = v.left.len().max(1);
    let (w, h) = (p.w as f32, p.h as f32);
    let (cx, cy) = (w * 0.5, h * 0.5);
    let m = w.min(h);
    let r0 = m * 0.17 * (1.0 + 0.10 * v.bass);
    let reach = m * 0.29;
    let gap = 4.0 * v.scale;
    // Bar width from the circumference, so bars never touch.
    let bw = ((PI * r0) / n as f32 * 0.62).clamp(1.0, 14.0 * v.scale);
    // The centre glows with the bass.
    p.disc(
        cx,
        cy,
        r0 - gap,
        mix(c.bg, c.low, 0.25 + 0.5 * v.bass),
        0.55,
    );
    p.ring(cx, cy, r0 - gap, (1.2 * v.scale).max(1.0), c.border, 0.9);
    for side in 0..2 {
        let vals = if side == 0 { v.left } else { v.right };
        let peaks = if side == 0 {
            v.peaks_left
        } else {
            v.peaks_right
        };
        for i in 0..n {
            // Bass at the top, treble at the bottom; left channel on the left.
            let t = PI * (i as f32 + 0.5) / n as f32;
            let ang = if side == 0 {
                -PI / 2.0 - t
            } else {
                -PI / 2.0 + t
            };
            let (dx, dy) = (ang.cos(), ang.sin());
            let val = vals.get(i).copied().unwrap_or(0.0);
            let len = val * reach;
            let a = (cx + dx * r0, cy + dy * r0);
            if len >= 0.5 {
                let b = (cx + dx * (r0 + len), cy + dy * (r0 + len));
                let col = mix(c.low, c.high, val.powf(0.8));
                if len > 4.0 * v.scale {
                    p.line(a, b, bw * 1.7, col, 0.10, true);
                }
                p.line(a, b, bw, col, 1.0, false);
            }
            if v.peaks {
                let pk = peaks.get(i).copied().unwrap_or(0.0) * reach;
                if pk > len + 3.0 * v.scale {
                    let q = (cx + dx * (r0 + pk), cy + dy * (r0 + pk));
                    p.disc(q.0, q.1, bw * 0.45, c.fg, 0.8);
                }
            }
        }
    }
}

fn noir(p: &mut Pixels, v: &View, c: &Colors) {
    // One calm line over the spectrum, a soft veil under it and a faint
    // reflection: quiet enough for a lock screen.
    let (w, h) = (p.w, p.h as f32);
    let margin = ((w as f32) * 0.06) as i32;
    let cols = (w - 2 * margin).max(1) as usize;
    let base = h * 0.70;
    let area = h * 0.42;
    let n = v.left.len();
    let mut vals = std::mem::take(&mut p.col);
    let mut pk = std::mem::take(&mut p.col2);
    let mut both = std::mem::take(&mut p.col3);
    both.clear();
    both.extend((0..n).map(|i| combined(v.left, v.right, i)));
    curve(&both, cols, &mut vals);
    both.clear();
    both.extend((0..n).map(|i| combined(v.peaks_left, v.peaks_right, i)));
    curve(&both, cols, &mut pk);
    let line = mix(c.bg, c.fg, 0.85);
    let veil = mix(c.bg, c.muted, 0.6);
    let lw = (1.4 * v.scale).max(1.0);
    for (i, val) in vals.iter().enumerate() {
        let x = margin + i as i32;
        // Edges fade in and out so the line has no hard ends.
        let edge = ((i.min(cols - 1 - i)) as f32 / (cols as f32 * 0.08)).min(1.0);
        let y = base - val * area;
        p.vgrad(
            x,
            y,
            base,
            0.24 * edge,
            mix(veil, c.bg, 0.25),
            mix(veil, c.bg, 0.9),
        );
        p.vspan(x, y - lw * 0.5, y + lw * 0.5, edge, |_| line);
        // The reflection: the veil's colour at the floor, fading downward.
        let rh = val * area * 0.3;
        let refl = mix(veil, c.bg, 0.9);
        for k in 0..(rh.ceil() as i32) {
            let a = 0.9 * edge * (1.0 - k as f32 / rh.max(1.0)).powi(2);
            p.blend(x, (base + 2.0 * v.scale) as i32 + k, refl, a);
        }
        if v.peaks {
            let py = base - pk[i] * area;
            if pk[i] > *val + 0.01 {
                p.vspan(x, py - 0.5, py + 0.5, 0.25 * edge, |_| c.muted);
            }
        }
    }
    // Join the columns of steep slopes: a line between neighbouring points.
    for i in 1..vals.len() {
        let (y0, y1) = (base - vals[i - 1] * area, base - vals[i] * area);
        if (y1 - y0).abs() > lw {
            let edge = ((i.min(cols - 1 - i)) as f32 / (cols as f32 * 0.08)).min(1.0);
            let x = (margin + i as i32) as f32;
            p.line((x - 0.5, y0), (x + 0.5, y1), lw, line, edge, false);
        }
    }
    p.col = vals;
    p.col2 = pk;
    p.col3 = both;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors() -> Colors {
        Colors::from_theme(0x0f0f10, 0xe5e5e5, 0xa8a8a8, 0x5a5a60, 0x2a2a2d)
    }

    #[test]
    fn every_style_draws_something_and_stays_inside() {
        let vals: Vec<f32> = (0..48).map(|i| i as f32 / 47.0).collect();
        let wave: Vec<f32> = (0..256).map(|i| (i as f32 * 0.1).sin() * 0.8).collect();
        for s in Style::ALL {
            let mut p = Pixels::new(320, 200);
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
            draw(&mut p, s, &v, &colors());
            let lit = p.px.iter().filter(|x| **x != 0x0f0f10).count();
            assert!(lit > 500, "{:?} drew {lit} pixels", s);
        }
    }

    #[test]
    fn silence_draws_only_the_frame() {
        let zero = vec![0.0; 48];
        let mut p = Pixels::new(320, 200);
        let v = View {
            left: &zero,
            right: &zero,
            scale: 1.0,
            ..Default::default()
        };
        draw(&mut p, Style::Bars, &v, &colors());
        let lit = p.px.iter().filter(|x| **x != 0x0f0f10).count();
        assert!(lit < 400, "{lit}");
    }

    #[test]
    fn styles_parse_and_cycle() {
        for s in Style::ALL {
            assert_eq!(Style::parse(s.name()), Some(s));
            assert_eq!(s.next().prev(), s);
        }
        assert_eq!(Style::parse("wave"), Some(Style::Scope));
        assert_eq!(Style::parse("nope"), None);
    }

    #[test]
    fn a_grey_accent_still_reads() {
        let c = colors();
        assert!(luma(c.high) > luma(c.low));
        assert!(luma(c.high) > 0.6);
    }

    #[test]
    fn lines_are_anti_aliased() {
        let mut p = Pixels::new(50, 50);
        p.clear(0);
        p.line((5.0, 5.0), (45.0, 30.0), 2.0, 0xffffff, 1.0, false);
        let partial = p.px.iter().filter(|x| **x != 0 && **x != 0xffffff).count();
        assert!(partial > 20);
    }
}
