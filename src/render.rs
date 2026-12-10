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

/// `v.floor() as i32` without a call into libm (x86-64 has no rounding
/// instruction before SSE4.1, and these run for every row of every line).
#[inline(always)]
pub(crate) fn fl(v: f32) -> i32 {
    let i = v as i32;
    if (i as f32) > v {
        i.saturating_sub(1)
    } else {
        i
    }
}

/// `v.ceil() as i32`, the same way.
#[inline(always)]
pub(crate) fn ce(v: f32) -> i32 {
    let i = v as i32;
    if (i as f32) < v {
        i.saturating_add(1)
    } else {
        i
    }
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
    pub(crate) lut: Vec<u32>,
    /// Noir's per-column scratch and its colour tables (the veil and the
    /// reflection on the background, by opacity).
    pub(crate) noir: Vec<[f32; 8]>,
    veil_t: Vec<(i64, i64, i32, i32)>,
    veil_lut: Vec<u32>,
    veil_key: [u32; 4],
    refl_lut: Vec<u32>,
    refl_key: [u32; 2],
    /// Drawing stays inside x0..x1, y0..y1.
    clip: [i32; 4],
    /// With `tracking` on, per row the columns `line` touched (first, last;
    /// first > last: none).
    pub(crate) touched: Vec<(i32, i32)>,
    pub(crate) tracking: bool,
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
            noir: Vec::new(),
            veil_t: Vec::new(),
            veil_lut: Vec::new(),
            veil_key: [0; 4],
            refl_lut: Vec::new(),
            refl_key: [0; 2],
            clip: [0; 4],
            touched: Vec::new(),
            tracking: false,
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
            self.touched = vec![(i32::MAX, i32::MIN); h as usize];
        }
        self.reset_clip();
    }

    /// Keep drawing inside `x0..x1`, `y0..y1` (and the picture).
    pub fn set_clip(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        self.clip = [x0.max(0), y0.max(0), x1.min(self.w), y1.min(self.h)];
    }

    pub fn reset_clip(&mut self) {
        self.clip = [0, 0, self.w, self.h];
    }

    pub fn clear(&mut self, c: u32) {
        self.px.fill(c);
    }

    /// Fill `x0..x1`, `y0..y1` (within the picture, not the clip).
    pub fn fill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: u32) {
        let (x0, x1) = (x0.max(0), x1.min(self.w));
        let (y0, y1) = (y0.max(0), y1.min(self.h));
        if x0 >= x1 {
            return;
        }
        let w = self.w as usize;
        for y in y0..y1 {
            let i = y as usize * w;
            self.px[i + x0 as usize..i + x1 as usize].fill(c);
        }
    }

    #[inline(always)]
    fn inside(&self, x: i32, y: i32) -> bool {
        x >= self.clip[0] && y >= self.clip[1] && x < self.clip[2] && y < self.clip[3]
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, c: u32, a: f32) {
        if !self.inside(x, y) || a <= 0.0 {
            return;
        }
        let i = (y * self.w + x) as usize;
        self.px[i] = if a >= 1.0 {
            c
        } else {
            blend_px(self.px[i], c, (a * 256.0) as u32)
        };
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

    /// [`Pixels::fade`] for columns `x0..x1` of row `y`.
    pub fn fade_span(&mut self, y: i32, x0: i32, x1: i32, c: u32, k: f32) {
        let (x0, x1) = (x0.max(0), x1.min(self.w));
        if y < 0 || y >= self.h || x0 >= x1 {
            return;
        }
        let i = (y * self.w) as usize;
        let row = &mut self.px[i + x0 as usize..i + x1 as usize];
        if k >= 0.999 {
            row.fill(c);
            return;
        }
        let k = (k * 256.0) as u32;
        for p in row.iter_mut() {
            *p = blend_px(*p, c, k);
        }
    }

    /// A vertical span of column `x` from `y0` (top) to `y1`, with
    /// fractional ends, coloured by `color(row)`, at opacity `a`. Inner rows
    /// are written without float work: the hot loop of every bar style.
    #[inline]
    fn vspan(&mut self, x: i32, y0: f32, y1: f32, a: f32, color: impl Fn(i32) -> u32) {
        if x < self.clip[0] || x >= self.clip[2] || y1 <= y0 || a <= 0.0 {
            return;
        }
        let top = y0.max(self.clip[1] as f32);
        let bot = y1.min(self.clip[3] as f32);
        if bot <= top {
            return;
        }
        let ti = fl(top);
        let bi = ce(bot).min(self.clip[3]);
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

    /// An anti-aliased line with round caps, `w` pixels wide. Each row is
    /// cut analytically: the pixels well inside are written at once, only
    /// the rim is measured pixel by pixel (along the line by the distance
    /// to it, which steps by a constant per pixel; past the ends by the
    /// distance to the end point).
    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), w: f32, c: u32, alpha: f32, glow: bool) {
        let hw = (w * 0.5).max(0.35);
        let ro = hw + 0.5;
        let ri = hw - 0.5;
        let seg = Seg::new(a, b);
        let [cx0, cy0, cx1, cy1] = self.clip;
        let ymin = fl(a.1.min(b.1) - ro).max(cy0);
        let ymax = ce(a.1.max(b.1) + ro).min(cy1 - 1);
        let alpha = alpha.min(1.0);
        let ai = (alpha * 256.0) as u32;
        let a256 = alpha * 256.0;
        let w = self.w as usize;
        let (ux, uy, len) = (seg.ux, seg.uy, seg.len);
        let (ex, ey) = (seg.bx - seg.ax, seg.by - seg.ay);
        // Rows further than `ro` from both ends cross only the band
        // between them: two straight edges, no square roots.
        let band_lo = a.1.min(b.1) + ro;
        let band_hi = a.1.max(b.1) - ro;
        for y in ymin..=ymax {
            let py = y as f32 + 0.5;
            let in_band = seg.side.is_some() && py > band_lo && py < band_hi && len > 1e-4;
            let cut = match seg.side {
                Some((k, inv)) if in_band => {
                    let cx = seg.ax + (py - seg.ay) * k;
                    let (eo, ei) = (ro * inv, ri * inv);
                    Some((cx - eo, cx + eo, (ri > 0.0).then_some((cx - ei, cx + ei))))
                }
                _ => seg.spans(py, ro, ri),
            };
            let Some((ol, or, inner)) = cut else {
                continue;
            };
            let x0 = ce(ol - 0.5).max(cx0);
            let x1 = fl(or - 0.5).min(cx1 - 1);
            if x0 > x1 {
                continue;
            }
            if self.tracking {
                let t = &mut self.touched[y as usize];
                t.0 = t.0.min(x0);
                t.1 = t.1.max(x1);
            }
            let (il, ir) = match inner {
                Some((l, r)) => (ce(l - 0.5).max(x0), fl(r - 0.5).min(x1)),
                None => (x1 + 1, x1),
            };
            let ry = py - seg.ay;
            let row = y as usize * w;
            let px = &mut self.px[row..row + w];
            // The rim: distance from the line (and along it) step by a
            // constant per pixel.
            let mut rim = |from: i32, to: i32| {
                if from > to {
                    return;
                }
                let fx = from as f32 + 0.5 - seg.ax;
                let mut perp = fx * uy - ry * ux;
                let mut along = fx * ux + ry * uy;
                if in_band && !glow {
                    // Away from the ends only the distance from the line
                    // counts: no branches.
                    for (j, p) in px[from as usize..=to as usize].iter_mut().enumerate() {
                        let d = (perp + uy * j as f32).abs();
                        let cov = (ro - d).clamp(0.0, 1.0);
                        let k = (a256 * cov) as u32;
                        *p = if k >= 256 { c } else { blend_px(*p, c, k) };
                    }
                    return;
                }
                for x in from..=to {
                    let d = if along <= 0.0 {
                        let fx = x as f32 + 0.5 - seg.ax;
                        (fx * fx + ry * ry).sqrt()
                    } else if along >= len {
                        let (qx, qy) = (x as f32 + 0.5 - seg.ax - ex, ry - ey);
                        (qx * qx + qy * qy).sqrt()
                    } else {
                        perp.abs()
                    };
                    perp += uy;
                    along += ux;
                    let cov = ro - d;
                    if cov <= 0.0 {
                        continue;
                    }
                    let cov = if cov > 1.0 { 1.0 } else { cov };
                    let p = &mut px[x as usize];
                    *p = if glow {
                        add_px(*p, c, (a256 * cov) as u32)
                    } else if alpha * cov >= 1.0 {
                        c
                    } else {
                        blend_px(*p, c, (a256 * cov) as u32)
                    };
                }
            };
            let left_end = il.min(x1 + 1);
            rim(x0, left_end - 1);
            rim((ir + 1).max(left_end), x1);
            if il <= ir {
                let span = &mut px[il as usize..=ir as usize];
                if glow {
                    for p in span.iter_mut() {
                        *p = add_px(*p, c, ai);
                    }
                } else if ai >= 256 {
                    span.fill(c);
                } else {
                    for p in span.iter_mut() {
                        *p = blend_px(*p, c, ai);
                    }
                }
            }
        }
    }

    /// A filled disc with an anti-aliased edge.
    fn disc(&mut self, cx: f32, cy: f32, r: f32, c: u32, a: f32) {
        let y0 = fl(cy - r - 1.0).max(self.clip[1]);
        let y1 = ce(cy + r + 1.0).min(self.clip[3] - 1);
        let ai = (a.min(1.0) * 256.0) as u32;
        let inner = (r - 0.5).max(0.0);
        let w = self.w as usize;
        for y in y0..=y1 {
            let dy = y as f32 + 0.5 - cy;
            if dy.abs() > r + 1.0 {
                continue;
            }
            let half = (r * r - dy * dy).max(0.0).sqrt();
            // The inside of the row at once, the rim pixel by pixel.
            let ih = (inner * inner - dy * dy).max(0.0).sqrt();
            let (fx0, fx1) = if ih > 0.0 {
                (
                    ce(cx - ih).max(self.clip[0]),
                    (fl(cx + ih) - 1).min(self.clip[2] - 1),
                )
            } else {
                (1, 0)
            };
            let x0 = fl(cx - half - 1.0).max(self.clip[0]);
            let x1 = ce(cx + half + 1.0).min(self.clip[2] - 1);
            let rim = |p: &mut Pixels, x: i32| {
                let dx = x as f32 + 0.5 - cx;
                let d = (dx * dx + dy * dy).sqrt();
                let cov = (r + 0.5 - d).clamp(0.0, 1.0);
                p.blend(x, y, c, a * cov);
            };
            if fx0 <= fx1 {
                for x in x0..fx0 {
                    rim(self, x);
                }
                for p in &mut self.px[y as usize * w + fx0 as usize..=y as usize * w + fx1 as usize]
                {
                    *p = blend_px(*p, c, ai);
                }
                for x in fx1 + 1..=x1 {
                    rim(self, x);
                }
            } else {
                for x in x0..=x1 {
                    rim(self, x);
                }
            }
        }
    }

    /// A ring (circle outline) of width `w`: only the pixels near the
    /// circle are measured.
    fn ring(&mut self, cx: f32, cy: f32, r: f32, w: f32, c: u32, a: f32) {
        let hw = (w * 0.5).max(0.35);
        let ro = r + hw + 0.5;
        let ri = (r - hw - 0.5).max(0.0);
        let y0 = fl(cy - ro).max(self.clip[1]);
        let y1 = ce(cy + ro).min(self.clip[3] - 1);
        for y in y0..=y1 {
            let dy = y as f32 + 0.5 - cy;
            if dy.abs() > ro {
                continue;
            }
            let xo = (ro * ro - dy * dy).sqrt();
            let xi = if dy.abs() < ri {
                (ri * ri - dy * dy).sqrt()
            } else {
                -1.0
            };
            let seg = |p: &mut Pixels, l: f32, rr: f32| {
                let x0 = ce(l - 0.5).max(p.clip[0]);
                let x1 = fl(rr - 0.5).min(p.clip[2] - 1);
                for x in x0..=x1 {
                    let dx = x as f32 + 0.5 - cx;
                    let d = (dx * dx + dy * dy).sqrt();
                    let cov = (hw + 0.5 - (d - r).abs()).clamp(0.0, 1.0);
                    p.blend(x, y, c, a * cov);
                }
            };
            if xi < 0.0 {
                seg(self, cx - xo, cx + xo);
            } else {
                seg(self, cx - xo, cx - xi);
                seg(self, cx + xi, cx + xo);
            }
        }
    }
}

/// `d` brightened by `c` times `a` (0..=256), each channel clipped.
#[inline(always)]
pub fn add_px(d: u32, c: u32, a: u32) -> u32 {
    let ch = |s: u32| ((((d >> s) & 0xff) + ((((c >> s) & 0xff) * a) >> 8)).min(255)) << s;
    ch(16) | ch(8) | ch(0)
}

/// A line segment and its row intersections, with what every row needs
/// worked out once.
struct Seg {
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    ux: f32,
    uy: f32,
    len: f32,
    /// `ux / uy` and `1 / |uy|` (the band's sides), `uy / ux` and `1 / ux`
    /// (its ends); `None` for a horizontal or vertical line.
    side: Option<(f32, f32)>,
    ends: Option<(f32, f32)>,
}

impl Seg {
    fn new(a: (f32, f32), b: (f32, f32)) -> Seg {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        let (ux, uy) = if len > 1e-4 {
            (dx / len, dy / len)
        } else {
            (1.0, 0.0)
        };
        Seg {
            ax: a.0,
            ay: a.1,
            bx: b.0,
            by: b.1,
            ux,
            uy,
            len,
            side: (uy.abs() > 1e-6).then(|| (ux / uy, 1.0 / uy.abs())),
            ends: (ux.abs() > 1e-6).then(|| (uy / ux, 1.0 / ux)),
        }
    }

    /// Where the row at height `py` crosses the points within `ro` of the
    /// segment (a capsule: the round ends and the band between them), and
    /// within `ri` (none if `ri` is not positive).
    #[inline]
    #[allow(clippy::type_complexity)]
    fn spans(&self, py: f32, ro: f32, ri: f32) -> Option<(f32, f32, Option<(f32, f32)>)> {
        #[inline(always)]
        fn mn(a: f32, b: f32) -> f32 {
            if a < b {
                a
            } else {
                b
            }
        }
        #[inline(always)]
        fn mx(a: f32, b: f32) -> f32 {
            if a > b {
                a
            } else {
                b
            }
        }
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut li, mut hi_i) = (f32::INFINITY, f32::NEG_INFINITY);
        let da = py - self.ay;
        let db = py - self.by;
        for (ex, d) in [(self.ax, da), (self.bx, db)] {
            let d2 = d * d;
            if d2 <= ro * ro {
                let s = (ro * ro - d2).sqrt();
                lo = mn(lo, ex - s);
                hi = mx(hi, ex + s);
                if ri > 0.0 && d2 <= ri * ri {
                    let s = (ri * ri - d2).sqrt();
                    li = mn(li, ex - s);
                    hi_i = mx(hi_i, ex + s);
                }
            }
        }
        if self.len > 1e-4 {
            let ry = da;
            // Between the two ends.
            let (b0, b1, ends_ok) = match self.ends {
                Some((k, inv)) => {
                    let b0 = self.ax - ry * k;
                    let b1 = b0 + self.len * inv;
                    (mn(b0, b1), mx(b0, b1), true)
                }
                None => {
                    let t = ry * self.uy;
                    (f32::NEG_INFINITY, f32::INFINITY, t >= 0.0 && t <= self.len)
                }
            };
            if ends_ok {
                // Within r of the line.
                let band = |r: f32| match self.side {
                    Some((k, inv)) => {
                        let c = self.ax + ry * k;
                        Some((mx(c - r * inv, b0), mn(c + r * inv, b1)))
                    }
                    None => (ry.abs() <= r).then_some((b0, b1)),
                };
                if let Some((s0, s1)) = band(ro) {
                    if s0 <= s1 {
                        lo = mn(lo, s0);
                        hi = mx(hi, s1);
                    }
                }
                if ri > 0.0 {
                    if let Some((s0, s1)) = band(ri) {
                        if s0 <= s1 {
                            li = mn(li, s0);
                            hi_i = mx(hi_i, s1);
                        }
                    }
                }
            }
        }
        (lo <= hi).then_some((lo, hi, (li <= hi_i).then_some((li, hi_i))))
    }
}

/// Catmull-Rom through `v` (evenly spaced over `w` columns) into `out`.
pub(crate) fn curve(v: &[f32], w: usize, out: &mut Vec<f32>) {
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
        let i = fl(f) as isize;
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

pub(crate) fn combined(l: &[f32], r: &[f32], i: usize) -> f32 {
    let a = l.get(i).copied().unwrap_or(0.0);
    let b = r.get(i).copied().unwrap_or(a);
    a.max(b)
}

/// How strongly a peak cap shows: it fades in over `ramp` pixels once it
/// is `gap` above its bar, instead of popping in and out at a threshold.
#[inline]
pub(crate) fn cap_alpha(above: f32, gap: f32, ramp: f32) -> f32 {
    ((above - gap) / ramp.max(1e-3)).clamp(0.0, 1.0)
}

/// Draw `style` over the whole picture.
pub fn draw(p: &mut Pixels, style: Style, v: &View, c: &Colors) {
    p.reset_clip();
    match style {
        Style::Scope => {
            // Phosphor: the previous picture fades instead of vanishing.
            p.fade(c.bg, scope_fade(v.dt));
            draw_scope(p, v, c);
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

/// How far the scope's previous picture fades in `dt` seconds.
pub(crate) fn scope_fade(dt: f32) -> f32 {
    1.0 - (-dt.max(0.001) / 0.045).exp()
}

/// Where the bars are.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BarsGeo {
    pub margin: f32,
    pub base: f32,
    pub area: f32,
    pub slot: f32,
    pub bw: f32,
    pub radius: f32,
    pub scale: f32,
    pub w: f32,
}

impl BarsGeo {
    pub fn new(w: i32, h: i32, n: usize, scale: f32) -> BarsGeo {
        let n = n.max(1);
        let (w, h) = (w as f32, h as f32);
        let margin = (w * 0.03).max(4.0 * scale);
        let top = h * 0.06;
        let base = h * 0.80;
        let slot = (w - 2.0 * margin) / n as f32;
        let bw = (slot * 0.72).max(1.0);
        BarsGeo {
            margin,
            base,
            area: base - top,
            slot,
            bw,
            radius: (bw * 0.5).min(6.0 * scale),
            scale,
            w,
        }
    }

    pub fn x(&self, i: usize) -> (f32, f32) {
        let x0 = self.margin + self.slot * i as f32 + (self.slot - self.bw) * 0.5;
        (x0, x0 + self.bw)
    }

    pub fn floor_row(&self) -> i32 {
        (self.base + self.scale) as i32
    }

    /// The bar gradient by row.
    pub fn lut(&self, h: i32, c: &Colors, out: &mut Vec<u32>) {
        out.clear();
        out.extend((0..h).map(|y| {
            mix(
                c.low,
                c.high,
                ((self.base - y as f32 - 0.5) / self.area)
                    .clamp(0.0, 1.0)
                    .powf(0.9),
            )
        }));
    }

    pub fn reflection(c: &Colors) -> u32 {
        mix(c.bg, mix(c.low, c.high, 0.3), 0.5)
    }

    /// The floor line over the columns `x0..x1`.
    pub fn floor(&self, p: &mut Pixels, c: &Colors, x0: i32, x1: i32) {
        let y = self.floor_row();
        for x in (self.margin as i32).max(x0)..((self.w - self.margin) as i32).min(x1) {
            p.blend(x, y, c.border, 0.6);
        }
    }

    /// The rows of bar `i`'s reflection that differ between bar heights
    /// `h0` and `h1` (pixels), as row ranges into `out`: the reflection is
    /// faint, so a small change of height leaves most rows' colour as it is.
    pub fn reflection_changes(
        &self,
        i: usize,
        h0: f32,
        h1: f32,
        c: &Colors,
        out: &mut Vec<(i32, i32)>,
    ) {
        let (bg, refl) = (c.bg, Self::reflection(c));
        let (x0, x1) = self.x(i);
        let (c0, c1) = (fl(x0), ce(x1));
        let cov = |x: i32| ((x + 1) as f32).min(x1) - (x as f32).max(x0);
        let covs = [cov(c0), cov((c0 + 1).min(c1 - 1)), cov(c1 - 1)];
        let ry = self.base + 2.0 * self.scale;
        let prof = |h: f32| {
            let rh = h * 0.32;
            (h >= 0.5, rh, ce(rh))
        };
        let (p0, p1) = (prof(h0), prof(h1));
        let level = |p: (bool, f32, i32), k: i32, c: f32| -> u32 {
            if !p.0 || k >= p.2 {
                return 0;
            }
            let a = 0.30 * (1.0 - k as f32 / p.1.max(1.0)).powi(2) * c;
            if a > 0.0 {
                (a * 256.0) as u32
            } else {
                0
            }
        };
        // The reflection lies on the background.
        let colour = |k: u32| blend_px(bg, refl, k);
        let mut run: Option<i32> = None;
        let kmax = p0.2.max(p1.2);
        for k in 0..=kmax {
            let differs = k < kmax
                && covs
                    .iter()
                    .any(|&c| c > 0.0 && colour(level(p0, k, c)) != colour(level(p1, k, c)));
            let y = (ry + k as f32) as i32;
            match (differs, run) {
                (true, None) => run = Some(y),
                (false, Some(a)) => {
                    out.push((a, y));
                    run = None;
                }
                _ => {}
            }
        }
    }

    /// Bar `i`, `val` of the full height, its cap at `pk`: the body with a
    /// rounded top, the reflection on the floor and the cap (`p.lut` holds
    /// the gradient).
    pub fn bar(&self, p: &mut Pixels, i: usize, val: f32, pk: f32, peaks: bool, c: &Colors) {
        let hgt = val * self.area;
        if hgt < 0.5 {
            return;
        }
        let (x0, x1) = self.x(i);
        let s = self.scale;
        let base = self.base;
        let y_top = base - hgt;
        let refl = Self::reflection(c);
        let lut = std::mem::take(&mut p.lut);
        let r = self.radius.min(hgt * 0.5);
        let rh = hgt * 0.32;
        let ry = base + 2.0 * s;
        for x in fl(x0)..ce(x1) {
            let cov = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
            if cov <= 0.0 {
                continue;
            }
            // Rounded top: a circle profile over the bar's width.
            let dx = (x as f32 + 0.5 - (x0 + x1) * 0.5).abs();
            let cap = if dx > self.bw * 0.5 - r {
                let e = dx - (self.bw * 0.5 - r);
                r - (r * r - e * e).max(0.0).sqrt()
            } else {
                0.0
            };
            p.vspan(x, y_top + cap, base, cov, |y| lut[y as usize]);
        }
        // The reflection on the floor, fading out, row by row.
        let cx0 = fl(x0).max(p.clip[0]);
        let cx1 = ce(x1).min(p.clip[2]);
        let k0 = fl(p.clip[1] as f32 - ry).max(0);
        let k1 = (ce(p.clip[3] as f32 - ry) + 1).min(ce(rh));
        let w = p.w as usize;
        for k in k0..k1 {
            let y = (ry + k as f32) as i32;
            if y < p.clip[1] || y >= p.clip[3] {
                continue;
            }
            let a = 0.30 * (1.0 - k as f32 / rh.max(1.0)).powi(2);
            for x in cx0..cx1 {
                let cov = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
                let a = a * cov;
                if a > 0.0 {
                    let i = y as usize * w + x as usize;
                    p.px[i] = blend_px(p.px[i], refl, (a * 256.0) as u32);
                }
            }
        }
        p.lut = lut;
        if peaks {
            let pkh = pk * self.area;
            let fade = cap_alpha(pkh - hgt, 1.0 * s, 2.0 * s);
            if fade > 0.0 {
                let y = base - pkh;
                let t = (1.6 * s).max(1.0);
                for x in fl(x0)..ce(x1) {
                    let cov = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
                    p.vspan(x, y - t, y, cov * 0.85 * fade, |_| c.fg);
                }
            }
        }
    }
}

fn bars(p: &mut Pixels, v: &View, c: &Colors) {
    let g = BarsGeo::new(p.w, p.h, v.left.len(), v.scale);
    let mut lut = std::mem::take(&mut p.lut);
    g.lut(p.h, c, &mut lut);
    p.lut = lut;
    for i in 0..v.left.len() {
        g.bar(
            p,
            i,
            combined(v.left, v.right, i),
            combined(v.peaks_left, v.peaks_right, i),
            v.peaks,
            c,
        );
    }
    g.floor(p, c, 0, p.w);
}

/// Where the stereo mirror's bars are.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MirrorGeo {
    pub margin: f32,
    pub mid: f32,
    pub reach: f32,
    pub slot: f32,
    pub bw: f32,
    pub cx: f32,
    pub scale: f32,
    pub w: f32,
}

impl MirrorGeo {
    pub fn new(w: i32, h: i32, n: usize, scale: f32) -> MirrorGeo {
        let n = n.max(1);
        let (w, h) = (w as f32, h as f32);
        let margin = (w * 0.02).max(4.0 * scale);
        let half = (w - 2.0 * margin) * 0.5;
        let slot = half / n as f32;
        MirrorGeo {
            margin,
            mid: h * 0.5,
            reach: h * 0.44,
            slot,
            bw: (slot * 0.66).max(1.0),
            cx: w * 0.5,
            scale,
            w,
        }
    }

    /// Bar `i` of `side` (0 left, 1 right): bass in the middle.
    pub fn x(&self, side: usize, i: usize) -> (f32, f32) {
        let off = self.slot * i as f32 + (self.slot - self.bw) * 0.5;
        if side == 0 {
            (self.cx - off - self.bw, self.cx - off)
        } else {
            (self.cx + off, self.cx + off + self.bw)
        }
    }

    pub fn lut(&self, h: i32, c: &Colors, out: &mut Vec<u32>) {
        out.clear();
        out.extend((0..h).map(|y| {
            mix(
                c.low,
                c.high,
                ((y as f32 + 0.5 - self.mid).abs() / self.reach)
                    .clamp(0.0, 1.0)
                    .powf(0.8),
            )
        }));
    }

    pub fn hair_row(&self) -> i32 {
        self.mid as i32
    }

    /// The hairline through the centre over the columns `x0..x1`.
    pub fn hair(&self, p: &mut Pixels, c: &Colors, x0: i32, x1: i32) {
        let y = self.hair_row();
        for x in (self.margin as i32).max(x0)..((self.w - self.margin) as i32).min(x1) {
            p.blend(x, y, c.border, 0.5);
        }
    }

    pub fn bar(
        &self,
        p: &mut Pixels,
        side: usize,
        i: usize,
        val: f32,
        pk: f32,
        peaks: bool,
        c: &Colors,
    ) {
        let (x0, x1) = self.x(side, i);
        let (mid, s) = (self.mid, self.scale);
        let e = val * self.reach;
        if e >= 0.5 {
            let lut = std::mem::take(&mut p.lut);
            for x in fl(x0)..ce(x1) {
                let cov = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
                if cov <= 0.0 {
                    continue;
                }
                p.vspan(x, mid - e, mid + e, cov, |y| lut[y as usize]);
            }
            p.lut = lut;
        }
        if peaks {
            let pk = pk * self.reach;
            let fade = cap_alpha(pk - e, 1.0 * s, 2.0 * s);
            if fade > 0.0 {
                let t = (1.4 * s).max(1.0);
                for x in fl(x0)..ce(x1) {
                    let cov = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
                    p.vspan(x, mid - pk - t, mid - pk, cov * 0.7 * fade, |_| c.fg);
                    p.vspan(x, mid + pk, mid + pk + t, cov * 0.7 * fade, |_| c.fg);
                }
            }
        }
    }
}

fn mirror(p: &mut Pixels, v: &View, c: &Colors) {
    // Bass in the middle, the left channel to the left, the right channel to
    // the right; each bar grows up and down from the centre line.
    let g = MirrorGeo::new(p.w, p.h, v.left.len(), v.scale);
    let mut lut = std::mem::take(&mut p.lut);
    g.lut(p.h, c, &mut lut);
    p.lut = lut;
    for side in 0..2 {
        let (vals, peaks) = if side == 0 {
            (v.left, v.peaks_left)
        } else {
            (v.right, v.peaks_right)
        };
        for i in 0..v.left.len() {
            g.bar(
                p,
                side,
                i,
                vals.get(i).copied().unwrap_or(0.0),
                peaks.get(i).copied().unwrap_or(0.0),
                v.peaks,
                c,
            );
        }
    }
    g.hair(p, c, 0, p.w);
}

pub(crate) fn draw_scope(p: &mut Pixels, v: &View, c: &Colors) {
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

/// Where the radial picture is (it breathes with the bass).
#[derive(Clone, Copy, Debug)]
pub(crate) struct RadialGeo {
    pub n: usize,
    pub cx: f32,
    pub cy: f32,
    pub r0: f32,
    pub reach: f32,
    pub gap: f32,
    pub bw: f32,
    pub scale: f32,
}

/// One radial bar: from `a` to `b`, `len` long, in `col`, its cap at `cap`
/// (if shown) with the cap's opacity.
pub(crate) struct Spoke {
    pub a: (f32, f32),
    pub b: (f32, f32),
    pub len: f32,
    pub col: u32,
    pub cap: Option<((f32, f32), f32)>,
}

impl RadialGeo {
    pub fn new(w: i32, h: i32, n: usize, bass: f32, scale: f32) -> RadialGeo {
        let n = n.max(1);
        let (w, h) = (w as f32, h as f32);
        let m = w.min(h);
        let r0 = m * 0.17 * (1.0 + 0.10 * bass);
        RadialGeo {
            n,
            cx: w * 0.5,
            cy: h * 0.5,
            r0,
            reach: m * 0.29,
            gap: 4.0 * scale,
            // Bar width from the circumference, so bars never touch.
            bw: ((PI * r0) / n as f32 * 0.62).clamp(1.0, 14.0 * scale),
            scale,
        }
    }

    pub fn centre_colour(c: &Colors, bass: f32) -> u32 {
        mix(c.bg, c.low, 0.25 + 0.5 * bass)
    }

    pub fn spoke(
        &self,
        side: usize,
        i: usize,
        val: f32,
        pk: f32,
        peaks: bool,
        c: &Colors,
    ) -> Spoke {
        // Bass at the top, treble at the bottom; left channel on the left.
        let t = PI * (i as f32 + 0.5) / self.n as f32;
        let ang = if side == 0 {
            -PI / 2.0 - t
        } else {
            -PI / 2.0 + t
        };
        let (dx, dy) = (ang.cos(), ang.sin());
        let len = val * self.reach;
        let r0 = self.r0;
        let a = (self.cx + dx * r0, self.cy + dy * r0);
        let b = (self.cx + dx * (r0 + len), self.cy + dy * (r0 + len));
        let cap = if peaks {
            let pk = pk * self.reach;
            let fade = cap_alpha(pk - len, 2.0 * self.scale, 2.0 * self.scale);
            (fade > 0.0).then_some({
                (
                    (self.cx + dx * (r0 + pk), self.cy + dy * (r0 + pk)),
                    0.8 * fade,
                )
            })
        } else {
            None
        };
        Spoke {
            a,
            b,
            len,
            col: mix(c.low, c.high, val.powf(0.8)),
            cap,
        }
    }

    /// The glow is drawn only around bars longer than this.
    pub fn glows(&self, len: f32) -> bool {
        len > 4.0 * self.scale
    }

    pub fn draw_spoke(&self, p: &mut Pixels, s: &Spoke, c: &Colors) {
        if s.len >= 0.5 {
            if self.glows(s.len) {
                p.line(s.a, s.b, self.bw * 1.7, s.col, 0.10, true);
            }
            p.line(s.a, s.b, self.bw, s.col, 1.0, false);
        }
        if let Some((q, a)) = s.cap {
            p.disc(q.0, q.1, self.bw * 0.45, c.fg, a);
        }
    }

    pub fn draw_centre(&self, p: &mut Pixels, bass: f32, c: &Colors) {
        // The centre glows with the bass.
        let r = self.r0 - self.gap;
        p.disc(self.cx, self.cy, r, Self::centre_colour(c, bass), 0.55);
        p.ring(
            self.cx,
            self.cy,
            r,
            (1.2 * self.scale).max(1.0),
            c.border,
            0.9,
        );
    }
}

fn radial(p: &mut Pixels, v: &View, c: &Colors) {
    let g = RadialGeo::new(p.w, p.h, v.left.len(), v.bass, v.scale);
    g.draw_centre(p, v.bass, c);
    for side in 0..2 {
        let (vals, peaks) = if side == 0 {
            (v.left, v.peaks_left)
        } else {
            (v.right, v.peaks_right)
        };
        for i in 0..v.left.len() {
            let s = g.spoke(
                side,
                i,
                vals.get(i).copied().unwrap_or(0.0),
                peaks.get(i).copied().unwrap_or(0.0),
                v.peaks,
                c,
            );
            g.draw_spoke(p, &s, c);
        }
    }
}

/// Where Noir's line is.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NoirGeo {
    pub margin: i32,
    pub cols: usize,
    pub base: f32,
    pub area: f32,
    pub lw: f32,
    pub scale: f32,
    pub line: u32,
    pub veil_top: u32,
    pub veil_bottom: u32,
    pub refl: u32,
    pub muted: u32,
    pub bg: u32,
}

impl NoirGeo {
    pub fn new(w: i32, h: i32, scale: f32, c: &Colors) -> NoirGeo {
        let margin = ((w as f32) * 0.06) as i32;
        let veil = mix(c.bg, c.muted, 0.6);
        NoirGeo {
            margin,
            cols: (w - 2 * margin).max(1) as usize,
            base: h as f32 * 0.70,
            area: h as f32 * 0.42,
            lw: (1.4 * scale).max(1.0),
            scale,
            line: mix(c.bg, c.fg, 0.85),
            veil_top: mix(veil, c.bg, 0.25),
            veil_bottom: mix(veil, c.bg, 0.9),
            refl: mix(veil, c.bg, 0.9),
            muted: c.muted,
            bg: c.bg,
        }
    }

    /// Edges fade in and out so the line has no hard ends.
    pub fn edge(&self, i: usize) -> f32 {
        let cols = self.cols;
        ((i.min(cols - 1 - i.min(cols - 1))) as f32 / (cols as f32 * 0.08)).min(1.0)
    }

    pub fn y(&self, val: f32) -> f32 {
        self.base - val * self.area
    }

    /// Columns `c0..c1`: the veil under the line, the line, the reflection
    /// and the peak. The veil and the reflection are drawn row by row (a
    /// column walk would touch a new cache line on every pixel).
    pub fn columns(
        &self,
        p: &mut Pixels,
        c0: usize,
        c1: usize,
        vals: &[f32],
        pks: &[f32],
        peaks: bool,
    ) {
        let ia = (p.clip[0] - self.margin).max(c0 as i32).max(0) as usize;
        let ib = ((p.clip[2] - self.margin).max(0) as usize)
            .min(c1)
            .min(vals.len());
        if ia >= ib {
            return;
        }
        let w = p.w as usize;
        let (c0v, c1v) = (self.veil_top, self.veil_bottom);
        // The veil, from the line down to the floor, a gradient per column.
        let mut cols = std::mem::take(&mut p.noir);
        cols.clear();
        let (cy0, cy1) = (p.clip[1] as f32, p.clip[3] as f32);
        let (mut ymin, mut ymax) = (i32::MAX, i32::MIN);
        for i in ia..ib {
            let y0 = self.y(vals[i]);
            let ai = (0.24 * self.edge(i)).min(1.0) * 256.0;
            let top = y0.max(cy0);
            let bot = self.base.min(cy1);
            let (ti, bi) = if bot > top && self.base > y0 && ai > 0.0 {
                (fl(top), ce(bot).min(p.clip[3]))
            } else {
                (0, 0)
            };
            if ti < bi {
                ymin = ymin.min(ti);
                ymax = ymax.max(bi);
            }
            let inv = 256.0 / (self.base - y0).max(1.0);
            cols.push([y0, top, bot, inv, ai, ti as f32, bi as f32, 0.0]);
        }
        // The veil lies on the background (the caller cleared it), so the
        // colour of a fully covered pixel is a table lookup.
        let bg = self.bg;
        let kc = (0.24f32 * 256.0) as u32;
        let key = [bg, c0v, c1v, kc];
        if p.veil_key != key || p.veil_lut.len() != 257 {
            p.veil_key = key;
            p.veil_lut.clear();
            p.veil_lut
                .extend((0..=256u32).map(|t| blend_px(bg, blend_px(c0v, c1v, t), kc)));
        }
        // Row by row over the columns (a column walk would touch a new
        // cache line on every pixel): t per column in 16.16 fixed point,
        // one step per row. Rows outside a column's veil get the
        // background, which they already have.
        let mut ts = std::mem::take(&mut p.veil_t);
        ts.clear();
        for c in cols.iter() {
            let [y0, _, _, inv, ai, ti, bi, _] = *c;
            let (r0, r1) = (ti as i32 + 1, bi as i32 - 1);
            let fast = ai as u32 == kc && r0 < r1;
            let step = (inv * 65536.0) as i64;
            // From row 0, so that any part of the column comes out the same.
            let t = ((0.5 - y0) * inv * 65536.0) as i64 + ymin.max(0) as i64 * step;
            ts.push(if fast {
                (t, step, r0, r1)
            } else {
                (0, 0, 0, 0)
            });
        }
        let lut = &p.veil_lut;
        for y in ymin.max(0)..ymax {
            let row = y as usize * w + self.margin as usize + ia;
            let out = &mut p.px[row..row + ts.len()];
            for (o, t) in out.iter_mut().zip(ts.iter_mut()) {
                let inside = y >= t.2 && y < t.3;
                let idx = if inside {
                    (t.0 >> 16).clamp(0, 256) as usize
                } else {
                    257
                };
                debug_assert!(!inside || *o == bg, "the veil lies on the background");
                if inside {
                    *o = lut[idx];
                }
                t.0 += t.1;
            }
        }
        p.veil_t = ts;
        // The partly covered first and last rows, and the edge columns.
        for (j, c) in cols.iter().enumerate() {
            let [y0, top, bot, inv, ai, ti, bi, _] = *c;
            let (ti, bi) = (ti as i32, bi as i32);
            if ti >= bi {
                continue;
            }
            let x = self.margin as usize + ia + j;
            let k = ai as u32;
            let colour = |y: i32| {
                let t = ((y as f32 + 0.5 - y0) * inv).clamp(0.0, 256.0) as u32;
                blend_px(c0v, c1v, t)
            };
            let edge = |p: &mut Pixels, y: i32| {
                let cov = ((y + 1) as f32).min(bot) - (y as f32).max(top);
                if cov > 0.0 {
                    let kk = if cov >= 1.0 {
                        k
                    } else {
                        (cov * k as f32) as u32
                    };
                    let i = y as usize * w + x;
                    p.px[i] = blend_px(p.px[i], colour(y), kk);
                }
            };
            edge(p, ti);
            if bi - 1 > ti {
                edge(p, bi - 1);
            }
            if k != kc {
                for y in ti + 1..bi - 1 {
                    let i = y as usize * w + x;
                    p.px[i] = blend_px(p.px[i], colour(y), k);
                }
            }
        }
        // The line over it.
        let line = self.line;
        let lw = self.lw;
        for i in ia..ib {
            let x = self.margin + i as i32;
            let y = self.y(vals[i]);
            p.vspan(x, y - lw * 0.5, y + lw * 0.5, self.edge(i), |_| line);
        }
        // The reflection: the veil's colour at the floor, fading downward.
        let ry = (self.base + 2.0 * self.scale) as i32;
        let mut kmax = 0;
        for (j, c) in cols.iter_mut().enumerate() {
            let rh = vals[ia + j] * self.area * 0.3;
            c[7] = rh;
            kmax = kmax.max(ce(rh));
        }
        let k0 = (p.clip[1] - ry).max(0);
        let k1 = (p.clip[3] - ry).min(kmax);
        let refl = self.refl;
        if p.refl_key != [bg, refl] || p.refl_lut.len() != 257 {
            p.refl_key = [bg, refl];
            p.refl_lut.clear();
            p.refl_lut
                .extend((0..=256u32).map(|k| blend_px(bg, refl, k)));
        }
        for (j, c) in cols.iter_mut().enumerate() {
            // 0.9 times the edge fade, and 1 / rh.
            c[0] = 0.9 * self.edge(ia + j);
            c[1] = 1.0 / c[7].max(1.0);
            c[2] = ce(c[7]) as f32;
        }
        for k in k0..k1 {
            let row = (ry + k) as usize * w + self.margin as usize;
            let kf = k as f32;
            for (j, c) in cols.iter().enumerate() {
                if kf >= c[2] {
                    continue;
                }
                let q = 1.0 - kf * c[1];
                let a = c[0] * q * q;
                if a > 0.0 {
                    let i = row + ia + j;
                    debug_assert_eq!(p.px[i], bg, "the reflection lies on the background");
                    p.px[i] = p.refl_lut[((a * 256.0) as u32).min(256) as usize];
                }
            }
        }
        p.noir = cols;
        if peaks {
            let muted = self.muted;
            for i in ia..ib {
                let fade = cap_alpha(pks[i] - vals[i], 0.005, 0.01);
                if fade > 0.0 {
                    let x = self.margin + i as i32;
                    let py = self.y(pks[i]);
                    p.vspan(x, py - 0.5, py + 0.5, 0.25 * self.edge(i) * fade, |_| muted);
                }
            }
        }
    }

    /// Join the columns of steep slopes: a line between column `i - 1`'s
    /// point and column `i`'s.
    pub fn join(&self, p: &mut Pixels, i: usize, prev: f32, val: f32) {
        let (y0, y1) = (self.y(prev), self.y(val));
        if (y1 - y0).abs() > self.lw {
            let edge = self.edge(i);
            let x = (self.margin + i as i32) as f32;
            p.line(
                (x - 0.5, y0),
                (x + 0.5, y1),
                self.lw,
                self.line,
                edge,
                false,
            );
        }
    }

    /// The curve of the bars and of the caps, one value per column.
    pub fn curves(&self, v: &View, vals: &mut Vec<f32>, pk: &mut Vec<f32>, both: &mut Vec<f32>) {
        let n = v.left.len();
        both.clear();
        both.extend((0..n).map(|i| combined(v.left, v.right, i)));
        curve(both, self.cols, vals);
        both.clear();
        both.extend((0..n).map(|i| combined(v.peaks_left, v.peaks_right, i)));
        curve(both, self.cols, pk);
    }
}

fn noir(p: &mut Pixels, v: &View, c: &Colors) {
    // One calm line over the spectrum, a soft veil under it and a faint
    // reflection: quiet enough for a lock screen.
    let g = NoirGeo::new(p.w, p.h, v.scale, c);
    let mut vals = std::mem::take(&mut p.col);
    let mut pk = std::mem::take(&mut p.col2);
    let mut both = std::mem::take(&mut p.col3);
    g.curves(v, &mut vals, &mut pk, &mut both);
    g.columns(p, 0, vals.len(), &vals, &pk, v.peaks);
    for i in 1..vals.len() {
        g.join(p, i, vals[i - 1], vals[i]);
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
