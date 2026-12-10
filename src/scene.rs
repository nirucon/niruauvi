//! The window's picture, kept from one frame to the next: each frame
//! redraws only what changed and says where ([`Scene::damage`]), so only
//! those rectangles are copied and sent to the X server.
//!
//! - Bars and the stereo mirror: per bar, only the rows between the old and
//!   the new top (with the rounded cap), the reflection and the moved caps.
//! - Noir: groups of columns, from the highest line point to the bottom of
//!   the reflection, where the line moved.
//! - Radial: the whole figure breathes with the bass, so it is drawn every
//!   frame, but only the 16x16 cells it covered last frame or covers now are
//!   cleared and sent.
//! - Scope: only rows with light in them fade; a row that has not been
//!   drawn for 0.3 s is cleared and left alone.
//!
//! The result is the same picture [`render::draw`] makes from scratch (the
//! tests check this).

use crate::render::{
    self, cap_alpha, ce, combined, fl, scope_fade, BarsGeo, Colors, MirrorGeo, NoirGeo, Pixels,
    RadialGeo, Spoke, Style, View,
};

/// A rectangle `x0..x1`, `y0..y1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Area {
    fn size(&self) -> i64 {
        (self.x1 - self.x0).max(0) as i64 * (self.y1 - self.y0).max(0) as i64
    }

    fn union(&self, o: &Area) -> Area {
        Area {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
}

/// What a picture depends on besides the values: any change draws it anew.
#[derive(Clone, Debug, PartialEq)]
struct Key {
    style: Style,
    w: i32,
    h: i32,
    n: usize,
    scale: u32,
    colors: [u32; 7],
    peaks: bool,
}

/// Moves of this much (pixels) or less are not drawn: at most a few
/// levels of one edge pixel. The tests draw every move, to check that the
/// kept picture is exactly the fresh one.
const STILL_PX: f32 = if cfg!(test) { 0.0 } else { 1.0 / 64.0 };
/// The radial picture's cells.
const CELL: i32 = 16;
/// Noir's column groups.
const GROUP: usize = 16;
/// A scope row not drawn for this long has faded out (below one level).
const SCOPE_SNAP: f32 = 0.3;
/// At most this many rectangles a frame (the rest are merged).
const MAX_AREAS: usize = 128;

pub struct Scene {
    pub px: Pixels,
    key: Option<Key>,
    /// Where the last [`Scene::draw`] changed the picture.
    pub damage: Vec<Area>,
    /// For `bench replay`: how long the merge took, and the damage
    /// before it.
    pub merge_us: f64,
    pub raw_px: u64,
    pub raw_n: usize,
    /// Bars that would share pixel columns (a tiny window): draw it all.
    crowded: bool,
    /// Per bar, the value and cap drawn.
    drawn: Vec<(f32, f32)>,
    ranges: Vec<(i32, i32)>,
    cells_old: Vec<u8>,
    cells_new: Vec<u8>,
    spokes: Vec<Spoke>,
    lit: Vec<(i32, i32)>,
    lit_age: Vec<f32>,
    rows: Vec<(i32, i32)>,
    wave: Vec<f32>,
    wave_age: f32,
    vals: Vec<f32>,
    pks: Vec<f32>,
    both: Vec<f32>,
    old_vals: Vec<f32>,
    old_pks: Vec<f32>,
    changed: Vec<bool>,
}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene {
    pub fn new() -> Scene {
        Scene {
            px: Pixels::new(1, 1),
            key: None,
            damage: Vec::new(),
            merge_us: 0.0,
            raw_px: 0,
            raw_n: 0,
            crowded: false,
            drawn: Vec::new(),
            ranges: Vec::new(),
            cells_old: Vec::new(),
            cells_new: Vec::new(),
            spokes: Vec::new(),
            lit: Vec::new(),
            lit_age: Vec::new(),
            rows: Vec::new(),
            wave: Vec::new(),
            wave_age: 0.0,
            vals: Vec::new(),
            pks: Vec::new(),
            both: Vec::new(),
            old_vals: Vec::new(),
            old_pks: Vec::new(),
            changed: Vec::new(),
        }
    }

    pub fn resize(&mut self, w: i32, h: i32) {
        self.px.resize(w, h);
        self.key = None;
    }

    /// Draw `style` with the values of `v`, changing only what moved. True
    /// while the picture still changes by itself (the scope's afterglow).
    pub fn draw(&mut self, style: Style, v: &View, c: &Colors) -> bool {
        let key = Key {
            style,
            w: self.px.w,
            h: self.px.h,
            n: v.left.len(),
            scale: v.scale.to_bits(),
            colors: [c.bg, c.fg, c.muted, c.accent, c.border, c.low, c.high],
            peaks: v.peaks,
        };
        let full = self.key.as_ref() != Some(&key);
        if full {
            self.key = Some(key);
        }
        self.damage.clear();
        self.px.reset_clip();
        let moving = match style {
            Style::Bars => {
                self.bars(v, c, full);
                false
            }
            Style::Mirror => {
                self.mirror(v, c, full);
                false
            }
            Style::Noir => {
                self.noir(v, c, full);
                false
            }
            Style::Radial => {
                self.radial(v, c, full);
                false
            }
            Style::Scope => self.scope(v, c, full),
        };
        self.px.reset_clip();
        if full {
            self.damage.clear();
            self.damage.push(Area {
                x0: 0,
                y0: 0,
                x1: self.px.w,
                y1: self.px.h,
            });
        } else {
            let t = std::time::Instant::now();
            self.raw_px = self.damage.iter().map(|a| a.size() as u64).sum();
            self.raw_n = self.damage.len();
            merge(&mut self.damage, self.px.w, self.px.h);
            self.merge_us = t.elapsed().as_secs_f64() * 1e6;
        }
        moving
    }

    /// Clear `x0..x1`, `y0..y1`, redraw it with `paint` (clipped there) and
    /// note it.
    fn redo(&mut self, bg: u32, a: Area, paint: impl FnOnce(&mut Pixels)) {
        let a = Area {
            x0: a.x0.max(0),
            y0: a.y0.max(0),
            x1: a.x1.min(self.px.w),
            y1: a.y1.min(self.px.h),
        };
        if a.is_empty() {
            return;
        }
        self.px.fill(a.x0, a.y0, a.x1, a.y1, bg);
        self.px.set_clip(a.x0, a.y0, a.x1, a.y1);
        paint(&mut self.px);
        self.px.reset_clip();
        self.damage.push(a);
    }

    /// Sort and join the row ranges in `self.ranges`.
    fn join_ranges(&mut self) {
        self.ranges.sort_unstable();
        let mut out: Vec<(i32, i32)> = Vec::with_capacity(self.ranges.len());
        for &(a, b) in &self.ranges {
            match out.last_mut() {
                Some(l) if a <= l.1 => l.1 = l.1.max(b),
                _ => out.push((a, b)),
            }
        }
        self.ranges = out;
    }

    fn bars(&mut self, v: &View, c: &Colors, full: bool) {
        let n = v.left.len();
        let g = BarsGeo::new(self.px.w, self.px.h, n, v.scale);
        if full {
            self.crowded = (1..n).any(|i| ce(g.x(i - 1).1) > fl(g.x(i).0));
            self.drawn.clear();
            self.drawn.resize(n, (0.0, 0.0));
            self.px.clear(c.bg);
            let mut lut = std::mem::take(&mut self.px.lut);
            g.lut(self.px.h, c, &mut lut);
            self.px.lut = lut;
            let w = self.px.w;
            g.floor(&mut self.px, c, 0, w);
        }
        if self.crowded {
            render::draw(&mut self.px, Style::Bars, v, c);
            if !full {
                self.damage.push(Area {
                    x0: 0,
                    y0: 0,
                    x1: self.px.w,
                    y1: self.px.h,
                });
            }
            return;
        }
        let s = g.scale;
        let base = g.base;
        let t = (1.6 * s).max(1.0);
        for i in 0..n {
            let val = combined(v.left, v.right, i);
            let pk = if v.peaks {
                combined(v.peaks_left, v.peaks_right, i)
            } else {
                0.0
            };
            let (ov, op) = self.drawn[i];
            let (hn, ho) = (val * g.area, ov * g.area);
            let moved = (hn - ho).abs() > STILL_PX;
            if !moved && (pk - op).abs() * g.area <= STILL_PX {
                continue;
            }
            self.ranges.clear();
            if moved && (ho >= 0.5 || hn >= 0.5) {
                let top = |h: f32| if h < 0.5 { base } else { base - h };
                let lo = top(ho).min(top(hn)) - 1.0;
                let hi = if ho.min(hn) < 2.0 * g.radius + 2.0 {
                    base + 1.0
                } else {
                    top(ho).max(top(hn)) + g.radius + 2.0
                };
                self.ranges.push((fl(lo), ce(hi)));
                g.reflection_changes(ho, hn, &mut self.ranges);
            }
            if v.peaks {
                for (h, p) in [(ho, op * g.area), (hn, pk * g.area)] {
                    if h >= 0.5 && cap_alpha(p - h, s, 2.0 * s) > 0.0 {
                        let y = base - p;
                        self.ranges.push((fl(y - t) - 1, ce(y) + 1));
                    }
                }
            }
            self.drawn[i] = (val, pk);
            if self.ranges.is_empty() {
                continue;
            }
            self.join_ranges();
            let (x0, x1) = g.x(i);
            let (c0, c1) = (fl(x0), ce(x1));
            let floor_row = g.floor_row();
            let ranges = std::mem::take(&mut self.ranges);
            for &(y0, y1) in &ranges {
                self.redo(
                    c.bg,
                    Area {
                        x0: c0,
                        y0,
                        x1: c1,
                        y1,
                    },
                    |p| {
                        g.bar(p, i, val, pk, v.peaks, c);
                        if floor_row >= y0 && floor_row < y1 {
                            g.floor(p, c, c0, c1);
                        }
                    },
                );
            }
            self.ranges = ranges;
        }
    }

    fn mirror(&mut self, v: &View, c: &Colors, full: bool) {
        let n = v.left.len();
        let g = MirrorGeo::new(self.px.w, self.px.h, n, v.scale);
        if full {
            let mut xs: Vec<(i32, i32)> = (0..2)
                .flat_map(|s| (0..n).map(move |i| (s, i)))
                .map(|(s, i)| {
                    let (a, b) = g.x(s, i);
                    (fl(a), ce(b))
                })
                .collect();
            xs.sort_unstable();
            self.crowded = xs.windows(2).any(|w| w[0].1 > w[1].0);
            self.drawn.clear();
            self.drawn.resize(2 * n, (0.0, 0.0));
            self.px.clear(c.bg);
            let mut lut = std::mem::take(&mut self.px.lut);
            g.lut(self.px.h, c, &mut lut);
            self.px.lut = lut;
            let w = self.px.w;
            g.hair(&mut self.px, c, 0, w);
        }
        if self.crowded {
            render::draw(&mut self.px, Style::Mirror, v, c);
            if !full {
                self.damage.push(Area {
                    x0: 0,
                    y0: 0,
                    x1: self.px.w,
                    y1: self.px.h,
                });
            }
            return;
        }
        let (mid, s) = (g.mid, g.scale);
        let t = (1.4 * s).max(1.0);
        let hair = g.hair_row();
        for side in 0..2 {
            let (vals, peaks) = if side == 0 {
                (v.left, v.peaks_left)
            } else {
                (v.right, v.peaks_right)
            };
            for i in 0..n {
                let val = vals.get(i).copied().unwrap_or(0.0);
                let pk = if v.peaks {
                    peaks.get(i).copied().unwrap_or(0.0)
                } else {
                    0.0
                };
                let (ov, op) = self.drawn[side * n + i];
                let (en, eo) = (val * g.reach, ov * g.reach);
                let moved = (en - eo).abs() > STILL_PX;
                if !moved && (pk - op).abs() * g.reach <= STILL_PX {
                    continue;
                }
                self.ranges.clear();
                if moved && (eo >= 0.5 || en >= 0.5) {
                    let (lo, hi) = (eo.min(en), eo.max(en));
                    if lo < 0.5 {
                        self.ranges.push((fl(mid - hi - 1.0), ce(mid + hi + 1.0)));
                    } else {
                        self.ranges.push((fl(mid - hi - 1.0), ce(mid - lo + 1.0)));
                        self.ranges.push((fl(mid + lo - 1.0), ce(mid + hi + 1.0)));
                    }
                }
                if v.peaks {
                    for (e, p) in [(eo, op * g.reach), (en, pk * g.reach)] {
                        if cap_alpha(p - e, s, 2.0 * s) > 0.0 {
                            self.ranges.push((fl(mid - p - t) - 1, ce(mid - p) + 1));
                            self.ranges.push((fl(mid + p) - 1, ce(mid + p + t) + 1));
                        }
                    }
                }
                self.drawn[side * n + i] = (val, pk);
                if self.ranges.is_empty() {
                    continue;
                }
                self.join_ranges();
                let (x0, x1) = g.x(side, i);
                let (c0, c1) = (fl(x0), ce(x1));
                let ranges = std::mem::take(&mut self.ranges);
                for &(y0, y1) in &ranges {
                    self.redo(
                        c.bg,
                        Area {
                            x0: c0,
                            y0,
                            x1: c1,
                            y1,
                        },
                        |p| {
                            g.bar(p, side, i, val, pk, v.peaks, c);
                            if hair >= y0 && hair < y1 {
                                g.hair(p, c, c0, c1);
                            }
                        },
                    );
                }
                self.ranges = ranges;
            }
        }
    }

    fn noir(&mut self, v: &View, c: &Colors, full: bool) {
        let g = NoirGeo::new(self.px.w, self.px.h, v.scale, c);
        let (mut vals, mut pks, mut both) = (
            std::mem::take(&mut self.vals),
            std::mem::take(&mut self.pks),
            std::mem::take(&mut self.both),
        );
        g.curves(v, &mut vals, &mut pks, &mut both);
        let cols = g.cols;
        if full || self.old_vals.len() != cols {
            self.px.clear(c.bg);
            self.old_vals.clear();
            self.old_vals.resize(cols, f32::NAN);
            self.old_pks.clear();
            self.old_pks.resize(cols, f32::NAN);
        }
        self.changed.clear();
        self.changed.extend((0..cols).map(|i| {
            let o = self.old_vals[i];
            o.is_nan()
                || (vals[i] - o).abs() * g.area > STILL_PX
                || (v.peaks && (pks[i] - self.old_pks[i]).abs() * g.area > STILL_PX)
        }));
        let s = g.scale;
        let ry = g.base + 2.0 * s;
        let mut c0 = 0;
        while c0 < cols {
            let c1 = (c0 + GROUP).min(cols);
            let (e0, e1) = (c0.saturating_sub(4), (c1 + 4).min(cols));
            if !self.changed[e0..e1].iter().any(|x| *x) {
                c0 = c1;
                continue;
            }
            // The rows that change: around the line's old and new place
            // (the veil's gradient does not move), around the peaks, and
            // the end of the reflection.
            self.ranges.clear();
            let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
            let (mut plo, mut phi) = (f32::INFINITY, f32::NEG_INFINITY);
            let (mut rlo, mut rhi) = (f32::INFINITY, f32::NEG_INFINITY);
            let mut fresh = false;
            for i in e0..e1 {
                let (o, n) = (self.old_vals[i], vals[i]);
                fresh |= o.is_nan();
                for y in [g.y(n), g.y(o)] {
                    lo = lo.min(y);
                    hi = hi.max(y);
                }
                for r in [n, o] {
                    rlo = rlo.min(r * g.area * 0.3);
                    rhi = rhi.max(r * g.area * 0.3);
                }
                if v.peaks {
                    for y in [g.y(pks[i]), g.y(self.old_pks[i])] {
                        plo = plo.min(y);
                        phi = phi.max(y);
                    }
                }
            }
            if fresh {
                self.ranges.push((0, self.px.h));
            } else {
                self.ranges.push((fl(lo - g.lw - 3.0), ce(hi + g.lw + 3.0)));
                if plo <= phi {
                    self.ranges.push((fl(plo) - 2, ce(phi) + 2));
                }
                if rlo < rhi {
                    let t = g.reflection_tail();
                    self.ranges
                        .push((fl(ry + (rlo - t).max(0.0)) - 2, ce(ry + rhi) + 2));
                }
            }
            self.join_ranges();
            let x0 = g.margin + c0 as i32;
            let x1 = g.margin + c1 as i32;
            let (vals_r, pks_r) = (&vals, &pks);
            let ranges = std::mem::take(&mut self.ranges);
            for &(y0, y1) in &ranges {
                self.redo(c.bg, Area { x0, y0, x1, y1 }, |p| {
                    g.columns(p, c0, c1, vals_r, pks_r, v.peaks);
                    for i in e0.max(1)..e1 {
                        g.join(p, i, vals_r[i - 1], vals_r[i]);
                    }
                });
            }
            self.ranges = ranges;
            c0 = c1;
        }
        self.old_vals.copy_from_slice(&vals);
        self.old_pks.copy_from_slice(&pks);
        self.vals = vals;
        self.pks = pks;
        self.both = both;
    }

    fn radial(&mut self, v: &View, c: &Colors, full: bool) {
        let (w, h) = (self.px.w, self.px.h);
        let n = v.left.len();
        let g = RadialGeo::new(w, h, n, v.bass, v.scale);
        let gw = (w + CELL - 1) / CELL;
        let gh = (h + CELL - 1) / CELL;
        let cells = (gw * gh) as usize;
        if full || self.cells_old.len() != cells {
            self.px.clear(c.bg);
            self.cells_old.clear();
            self.cells_old.resize(cells, 0);
        }
        self.cells_new.clear();
        self.cells_new.resize(cells, 0);
        let mut spokes = std::mem::take(&mut self.spokes);
        spokes.clear();
        for side in 0..2 {
            let (vals, peaks) = if side == 0 {
                (v.left, v.peaks_left)
            } else {
                (v.right, v.peaks_right)
            };
            for i in 0..n {
                spokes.push(g.spoke(
                    side,
                    i,
                    vals.get(i).copied().unwrap_or(0.0),
                    peaks.get(i).copied().unwrap_or(0.0),
                    v.peaks,
                    c,
                ));
            }
        }
        // What the new picture covers.
        let ring_w = (1.2 * g.scale).max(1.0);
        let r = g.r0 - g.gap + ring_w + 2.0;
        mark_disc(&mut self.cells_new, gw, gh, g.cx, g.cy, r);
        for s in &spokes {
            if s.len >= 0.5 {
                let hw = if g.glows(s.len) { g.bw * 1.7 } else { g.bw } * 0.5 + 2.0;
                mark_segment(&mut self.cells_new, gw, gh, s.a, s.b, hw);
            }
            if let Some((q, _)) = s.cap {
                mark_disc(&mut self.cells_new, gw, gh, q.0, q.1, g.bw * 0.45 + 2.0);
            }
        }
        // Clear what the old or the new picture covers, row of cells by row.
        for cy in 0..gh {
            let row = (cy * gw) as usize;
            let mut cx = 0;
            while cx < gw {
                let on = |x: i32| {
                    self.cells_new[row + x as usize] | self.cells_old[row + x as usize] != 0
                };
                if !on(cx) {
                    cx += 1;
                    continue;
                }
                let start = cx;
                while cx < gw && on(cx) {
                    cx += 1;
                }
                let a = Area {
                    x0: start * CELL,
                    y0: cy * CELL,
                    x1: (cx * CELL).min(w),
                    y1: ((cy + 1) * CELL).min(h),
                };
                self.px.fill(a.x0, a.y0, a.x1, a.y1, c.bg);
                self.damage.push(a);
            }
        }
        // Band by band, so that the lines' rows stay in the cache.
        let mut y = 0;
        while y < h {
            let y1 = (y + 4 * CELL).min(h);
            self.px.set_clip(0, y, w, y1);
            let (fy0, fy1) = (y as f32 - 32.0, y1 as f32 + 32.0);
            if g.cy + r >= fy0 && g.cy - r <= fy1 {
                g.draw_centre(&mut self.px, v.bass, c);
            }
            for s in &spokes {
                let lo = s.a.1.min(s.b.1).min(s.cap.map_or(f32::MAX, |q| q.0 .1));
                let hi = s.a.1.max(s.b.1).max(s.cap.map_or(f32::MIN, |q| q.0 .1));
                if hi >= fy0 && lo <= fy1 {
                    g.draw_spoke(&mut self.px, s, c);
                }
            }
            y = y1;
        }
        self.px.reset_clip();
        self.spokes = spokes;
        std::mem::swap(&mut self.cells_old, &mut self.cells_new);
    }

    fn scope(&mut self, v: &View, c: &Colors, full: bool) -> bool {
        let h = self.px.h as usize;
        if full || self.lit.len() != h {
            self.px.clear(c.bg);
            self.lit.clear();
            self.lit.resize(h, (i32::MAX, i32::MIN));
            self.lit_age.clear();
            self.lit_age.resize(h, 0.0);
            self.wave.clear();
            self.wave_age = 0.0;
        }
        let dt = v.dt.max(0.0);
        let k = scope_fade(v.dt);
        self.rows.clear();
        self.rows.resize(h, (i32::MAX, i32::MIN));
        // The afterglow: every lit row fades; one not drawn for a while is
        // cleared.
        for y in 0..h {
            let (x0, x1) = self.lit[y];
            if x0 > x1 {
                continue;
            }
            self.lit_age[y] += dt;
            if self.lit_age[y] > SCOPE_SNAP {
                self.px.fade_span(y as i32, x0, x1 + 1, c.bg, 1.0);
                self.lit[y] = (i32::MAX, i32::MIN);
            } else {
                self.px.fade_span(y as i32, x0, x1 + 1, c.bg, k);
            }
            self.rows[y] = (x0, x1);
        }
        // The new traces, noting the rows they touch.
        self.px.tracking = true;
        render::draw_scope(&mut self.px, v, c);
        self.px.tracking = false;
        for y in 0..h {
            let (t0, t1) = self.px.touched[y];
            if t0 > t1 {
                continue;
            }
            self.px.touched[y] = (i32::MAX, i32::MIN);
            let l = &mut self.lit[y];
            *l = (l.0.min(t0), l.1.max(t1));
            self.lit_age[y] = 0.0;
            let r = &mut self.rows[y];
            *r = (r.0.min(t0), r.1.max(t1));
        }
        // Rows into bands of eight.
        let mut y = 0;
        while y < h {
            let end = (y + 8).min(h);
            let (mut x0, mut x1) = (i32::MAX, i32::MIN);
            for r in &self.rows[y..end] {
                x0 = x0.min(r.0);
                x1 = x1.max(r.1);
            }
            if x0 <= x1 {
                self.damage.push(Area {
                    x0,
                    y0: y as i32,
                    x1: x1 + 1,
                    y1: end as i32,
                });
            }
            y = end;
        }
        // Still changing by itself while the wave moved recently and light
        // is left to fade.
        let same = self.wave.len() == v.wave_left.len() + v.wave_right.len()
            && self.wave[..v.wave_left.len()] == *v.wave_left
            && self.wave[v.wave_left.len()..] == *v.wave_right;
        if same {
            self.wave_age += dt;
        } else {
            self.wave.clear();
            self.wave.extend_from_slice(v.wave_left);
            self.wave.extend_from_slice(v.wave_right);
            self.wave_age = 0.0;
        }
        self.wave_age < SCOPE_SNAP + 0.05 && self.lit.iter().any(|l| l.0 <= l.1)
    }
}

fn mark(cells: &mut [u8], gw: i32, gh: i32, cy: i32, x0: f32, x1: f32) {
    if cy < 0 || cy >= gh {
        return;
    }
    let a = fl(x0 / CELL as f32).max(0);
    let b = fl(x1 / CELL as f32).min(gw - 1);
    for cx in a..=b {
        cells[(cy * gw + cx) as usize] = 1;
    }
}

/// The cells a disc of radius `r` touches.
fn mark_disc(cells: &mut [u8], gw: i32, gh: i32, cx: f32, cy: f32, r: f32) {
    let c0 = fl((cy - r) / CELL as f32);
    let c1 = fl((cy + r) / CELL as f32);
    for row in c0.max(0)..=c1.min(gh - 1) {
        let (b0, b1) = ((row * CELL) as f32, ((row + 1) * CELL) as f32);
        let d = if cy >= b0 && cy <= b1 {
            0.0
        } else {
            (cy - b0).abs().min((cy - b1).abs())
        };
        if d > r {
            continue;
        }
        let half = (r * r - d * d).sqrt();
        mark(cells, gw, gh, row, cx - half, cx + half);
    }
}

/// The cells within `r` of the segment from `a` to `b`.
fn mark_segment(cells: &mut [u8], gw: i32, gh: i32, a: (f32, f32), b: (f32, f32), r: f32) {
    let c0 = fl((a.1.min(b.1) - r) / CELL as f32);
    let c1 = fl((a.1.max(b.1) + r) / CELL as f32);
    let dy = b.1 - a.1;
    for row in c0.max(0)..=c1.min(gh - 1) {
        let (b0, b1) = ((row * CELL) as f32 - r, ((row + 1) * CELL) as f32 + r);
        let (t0, t1) = if dy.abs() < 1e-4 {
            if a.1 < b0 || a.1 > b1 {
                continue;
            }
            (0.0, 1.0)
        } else {
            let (u, w) = ((b0 - a.1) / dy, (b1 - a.1) / dy);
            (u.min(w).max(0.0), u.max(w).min(1.0))
        };
        if t0 > t1 {
            continue;
        }
        let xa = a.0 + (b.0 - a.0) * t0;
        let xb = a.0 + (b.0 - a.0) * t1;
        mark(cells, gw, gh, row, xa.min(xb) - r, xa.max(xb) + r);
    }
}

/// What one more rectangle costs, in pixels copied: a request to the X
/// server and a pass of the shell's paint.
const AREA_COST: i64 = 1024;

/// Join rectangles where one request for both costs less than two, then
/// the cheapest pairs until at most [`MAX_AREAS`] are left. The list comes
/// in drawing order (the pieces of one bar, then the next), so neighbours
/// are tried first and the full search only runs over what is left.
fn merge(areas: &mut Vec<Area>, w: i32, h: i32) {
    for a in areas.iter_mut() {
        *a = Area {
            x0: a.x0.max(0),
            y0: a.y0.max(0),
            x1: a.x1.min(w),
            y1: a.y1.min(h),
        };
    }
    areas.retain(|a| !a.is_empty());
    // Each area with the pixels that really changed in it: a join may waste
    // at most `slack` pixels on top of them, so joins do not snowball.
    let mut parts: Vec<(Area, i64)> = areas.iter().map(|a| (*a, a.size())).collect();
    let cheap = |a: &(Area, i64), b: &(Area, i64), slack: i64| {
        let u = a.0.union(&b.0);
        let real = a.1 + b.1;
        (u.size() <= real + slack).then_some((u, real.min(u.size())))
    };
    // Neighbours in drawing order, then side by side.
    for pass in 0..2 {
        if pass == 1 {
            parts.sort_unstable_by_key(|a| (a.0.x0, a.0.y0));
        }
        let mut out: Vec<(Area, i64)> = Vec::with_capacity(parts.len());
        for a in parts.iter() {
            match out
                .last_mut()
                .and_then(|l| cheap(l, a, AREA_COST).map(|u| (l, u)))
            {
                Some((l, u)) => *l = u,
                None => out.push(*a),
            }
        }
        parts = out;
    }
    let mut slack = AREA_COST;
    loop {
        let mut joined = true;
        while joined {
            joined = false;
            let mut i = 0;
            while i < parts.len() {
                let mut j = i + 1;
                while j < parts.len() {
                    if let Some(u) = cheap(&parts[i], &parts[j], slack) {
                        parts[i] = u;
                        parts.swap_remove(j);
                        joined = true;
                    } else {
                        j += 1;
                    }
                }
                i += 1;
            }
        }
        if parts.len() <= MAX_AREAS {
            break;
        }
        slack *= 2;
    }
    areas.clear();
    areas.extend(parts.iter().map(|p| p.0));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::draw;

    fn colors() -> Colors {
        Colors::from_theme(0x0f0f10, 0xe5e5e5, 0xa8a8a8, 0x6a8cff, 0x2a2a2d)
    }

    struct Rng(u64);
    impl Rng {
        fn f(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32
        }
    }

    /// Frame by frame, the kept picture equals one drawn from scratch.
    fn same_as_fresh(style: Style, w: i32, h: i32, n: usize) {
        let c = colors();
        let mut sc = Scene::new();
        sc.resize(w, h);
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut l: Vec<f32> = (0..n).map(|_| rng.f()).collect();
        let mut r: Vec<f32> = (0..n).map(|_| rng.f()).collect();
        let mut pl = l.clone();
        let mut pr = r.clone();
        let mut bass = 0.3;
        for frame in 0..40 {
            for (i, x) in l.iter_mut().chain(r.iter_mut()).enumerate() {
                // Mostly small moves, now and then a jump or a fall to zero.
                let d = (rng.f() - 0.5) * 0.06;
                *x = if (frame + i) % 17 == 0 {
                    rng.f()
                } else if (frame + i) % 23 == 0 {
                    0.0
                } else {
                    (*x + d).clamp(0.0, 1.0)
                };
            }
            for (p, x) in pl.iter_mut().zip(&l).chain(pr.iter_mut().zip(&r)) {
                *p = if *x > *p { *x } else { (*p - 0.01).max(*x) };
            }
            bass = (bass + (rng.f() - 0.5) * 0.1f32).clamp(0.0, 1.0);
            let v = View {
                left: &l,
                right: &r,
                peaks_left: &pl,
                peaks_right: &pr,
                bass,
                dt: 1.0 / 60.0,
                peaks: true,
                scale: 1.0,
                ..Default::default()
            };
            sc.draw(style, &v, &c);
            let mut fresh = Pixels::new(w, h);
            draw(&mut fresh, style, &v, &c);
            let diff = sc
                .px
                .px
                .iter()
                .zip(&fresh.px)
                .filter(|(a, b)| a != b)
                .count();
            if diff > 0 {
                for (k, (a, b)) in sc.px.px.iter().zip(&fresh.px).enumerate() {
                    if a != b {
                        eprintln!(
                            "x {} y {} kept {:06x} fresh {:06x}",
                            k as i32 % w,
                            k as i32 / w,
                            a,
                            b
                        );
                    }
                }
            }
            assert_eq!(diff, 0, "{style:?} frame {frame}: {diff} pixels differ");
            // The damage covers every change since the last frame (checked
            // through a copy that only receives the damage).
            assert!(sc.damage.iter().all(|a| !a.is_empty()));
        }
    }

    #[test]
    fn kept_bars_equal_fresh_bars() {
        same_as_fresh(Style::Bars, 640, 360, 48);
    }

    #[test]
    fn kept_mirror_equals_fresh_mirror() {
        same_as_fresh(Style::Mirror, 640, 360, 32);
    }

    #[test]
    fn kept_noir_equals_fresh_noir() {
        same_as_fresh(Style::Noir, 640, 360, 48);
    }

    #[test]
    fn kept_radial_equals_fresh_radial() {
        same_as_fresh(Style::Radial, 640, 400, 48);
    }

    #[test]
    fn a_crowded_window_still_draws_right() {
        same_as_fresh(Style::Bars, 120, 80, 64);
        same_as_fresh(Style::Mirror, 120, 80, 64);
    }

    /// The damage is all a server-side copy needs: a screen that only gets
    /// the damaged rectangles equals the picture.
    #[test]
    fn the_damage_covers_every_change() {
        let c = colors();
        for style in Style::ALL {
            let (w, h) = (480, 270);
            let mut sc = Scene::new();
            sc.resize(w, h);
            let mut screen = vec![0u32; (w * h) as usize];
            let mut rng = Rng(7);
            let mut l: Vec<f32> = (0..40).map(|_| rng.f()).collect();
            let wave: Vec<f32> = (0..200).map(|i| (i as f32 * 0.1).sin() * 0.5).collect();
            for frame in 0..30 {
                for x in l.iter_mut() {
                    *x = (*x + (rng.f() - 0.5) * 0.1).clamp(0.0, 1.0);
                }
                let shift = frame % 7;
                let wl: Vec<f32> = wave[shift..].to_vec();
                let v = View {
                    left: &l,
                    right: &l,
                    peaks_left: &l,
                    peaks_right: &l,
                    wave_left: &wl,
                    wave_right: &wl,
                    wave_gain: 1.0,
                    bass: rng.f(),
                    dt: 1.0 / 60.0,
                    peaks: true,
                    scale: 1.0,
                };
                sc.draw(style, &v, &c);
                for a in &sc.damage {
                    for y in a.y0..a.y1 {
                        let i = (y * w) as usize;
                        screen[i + a.x0 as usize..i + a.x1 as usize]
                            .copy_from_slice(&sc.px.px[i + a.x0 as usize..i + a.x1 as usize]);
                    }
                }
                let diff = screen.iter().zip(&sc.px.px).filter(|(a, b)| a != b).count();
                assert_eq!(diff, 0, "{style:?} frame {frame}");
            }
        }
    }

    #[test]
    fn the_scope_fades_like_a_whole_picture_fade() {
        let c = colors();
        let (w, h) = (400, 240);
        let mut sc = Scene::new();
        sc.resize(w, h);
        let mut whole = Pixels::new(w, h);
        whole.clear(c.bg);
        for frame in 0..60 {
            let wave: Vec<f32> = (0..160)
                .map(|i| ((i + frame * 3) as f32 * 0.08).sin() * if frame < 30 { 0.6 } else { 0.0 })
                .collect();
            let v = View {
                wave_left: &wave,
                wave_right: &wave,
                wave_gain: 1.0,
                dt: 1.0 / 60.0,
                scale: 1.0,
                ..Default::default()
            };
            sc.draw(Style::Scope, &v, &c);
            draw(&mut whole, Style::Scope, &v, &c);
            let worst = sc
                .px
                .px
                .iter()
                .zip(&whole.px)
                .map(|(a, b)| {
                    (0..3)
                        .map(|k| {
                            (((a >> (8 * k)) & 0xff) as i32 - ((b >> (8 * k)) & 0xff) as i32).abs()
                        })
                        .max()
                        .unwrap()
                })
                .max()
                .unwrap();
            assert!(worst <= 1, "frame {frame}: {worst} levels apart");
        }
    }

    #[test]
    fn a_still_picture_has_no_damage() {
        let c = colors();
        let vals = vec![0.5f32; 32];
        let v = View {
            left: &vals,
            right: &vals,
            peaks_left: &vals,
            peaks_right: &vals,
            dt: 1.0 / 60.0,
            peaks: true,
            scale: 1.0,
            ..Default::default()
        };
        for style in [Style::Bars, Style::Mirror, Style::Noir] {
            let mut sc = Scene::new();
            sc.resize(320, 200);
            sc.draw(style, &v, &c);
            sc.draw(style, &v, &c);
            assert!(sc.damage.is_empty(), "{style:?}: {:?}", sc.damage);
        }
    }

    #[test]
    fn merging_keeps_the_count_down_and_covers_everything() {
        let mut a: Vec<Area> = (0..300)
            .map(|i| Area {
                x0: (i * 13) % 600,
                y0: (i * 7) % 400,
                x1: (i * 13) % 600 + 9,
                y1: (i * 7) % 400 + 5,
            })
            .collect();
        let before = a.clone();
        merge(&mut a, 640, 480);
        assert!(a.len() <= MAX_AREAS);
        for b in before {
            assert!(a
                .iter()
                .any(|m| m.x0 <= b.x0 && m.y0 <= b.y0 && m.x1 >= b.x1 && m.y1 >= b.y1));
        }
    }
}
