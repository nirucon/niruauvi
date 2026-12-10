//! Motion on the audio's own time line, as NIRUKIT's retro spectrum does
//! it: frames are kept on their capture time ([`History`]), a picture shows
//! the heights one presentation [`Delay`] before now, interpolated between
//! the two frames around that moment, and [`Glide`] moves the bars there.
//! Painted on an even clock ([`next_due`]), the picture moves evenly
//! whatever the arrival pattern of the frames (PipeWire hands over audio in
//! blocks, so at 60 frames a second some frames carry no new audio: they
//! are recognised by their capture time and dropped).
//!
//! [`Smoothing`] chooses the glide's [`Motion`]: `calm` (the default),
//! `balanced` or `direct`. Everything is a function of the real time step,
//! so the motion is the same at any repaint rate.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How many recent frames [`History`] keeps.
pub const HISTORY: usize = 12;

/// How the spectrum moves: the `smoothing` setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Smoothing {
    /// Small movements settle slowly, beats still rise at once: the
    /// calmest picture (about 40 ms from sound to bar).
    #[default]
    Calm,
    /// More of the music's detail, a little more restless.
    Balanced,
    /// Almost the analysis as it is: the least delay and the most motion.
    Direct,
}

impl Smoothing {
    pub const ALL: [Smoothing; 3] = [Smoothing::Calm, Smoothing::Balanced, Smoothing::Direct];

    /// `calm`, `balanced` or `direct`.
    pub fn parse(s: &str) -> Option<Smoothing> {
        match s.trim().to_ascii_lowercase().as_str() {
            "calm" => Some(Smoothing::Calm),
            "balanced" => Some(Smoothing::Balanced),
            "direct" => Some(Smoothing::Direct),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Smoothing::Calm => "calm",
            Smoothing::Balanced => "balanced",
            Smoothing::Direct => "direct",
        }
    }

    /// The motion of this setting (the values NIRUKIT 0.9.0 chose by
    /// measurement).
    pub fn motion(self) -> Motion {
        match self {
            Smoothing::Calm => Motion {
                attack: 0.012,
                settle_fast: 0.008,
                settle_slow: 0.40,
                settle_width: 0.30,
                gravity: 3.5,
                blur: 0.45,
            },
            Smoothing::Balanced => Motion {
                attack: 0.012,
                settle_fast: 0.008,
                settle_slow: 0.18,
                settle_width: 0.20,
                gravity: 4.5,
                blur: 0.35,
            },
            Smoothing::Direct => Motion {
                attack: 0.010,
                settle_fast: 0.0,
                settle_slow: 0.0,
                settle_width: 0.0,
                gravity: 6.0,
                blur: 0.20,
            },
        }
    }
}

/// The parameters of [`Glide`]: times in seconds, heights in 0..1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    /// Rise time constant of a bar towards its settled level.
    pub attack: f32,
    /// The settled level follows the analysis with a time constant between
    /// `settle_fast` (for a change of `settle_width` or more: a beat) and
    /// `settle_slow` (for a small change: the flicker of the analysis).
    /// 0 for no settling.
    pub settle_fast: f32,
    pub settle_slow: f32,
    pub settle_width: f32,
    /// Fall acceleration in heights per second squared: a bar falls the
    /// faster the longer it falls.
    pub gravity: f32,
    /// How much of each bar's neighbours' mean is mixed into it (0..1).
    pub blur: f32,
}

/// One frame on the audio's time line.
#[derive(Clone, Debug)]
struct Timed {
    /// When the newest sample analysed was captured.
    at: Instant,
    /// The service's CLOCK_MONOTONIC capture time (0: unknown, the silent
    /// frame), to recognise a frame without new audio exactly.
    captured_ns: u64,
    /// How long after its newest sample the frame arrived.
    lag: Option<Duration>,
    heights: Vec<f32>,
}

/// The recent frames, oldest first, at most one per capture time. Heights
/// are any number of values per frame (both channels side by side, say).
#[derive(Clone, Debug, Default)]
pub struct History {
    frames: VecDeque<Timed>,
    /// Buffers of dropped frames, reused (no allocation per frame).
    spare: Vec<Vec<f32>>,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a frame that arrived at `arrived`, `lag` after its newest sample
    /// (`None`: unknown, as for a silent frame). A frame with the same
    /// capture time as the last one (no new audio) replaces it instead of
    /// standing for a moment of its own.
    pub fn push(
        &mut self,
        arrived: Instant,
        captured_ns: u64,
        lag: Option<Duration>,
        heights: &[f32],
    ) {
        if let Some(last) = self.frames.back_mut() {
            if captured_ns != 0 && captured_ns == last.captured_ns {
                last.heights.clear();
                last.heights.extend_from_slice(heights);
                return;
            }
        }
        let at = lag
            .and_then(|lag| arrived.checked_sub(lag))
            .unwrap_or(arrived);
        // Never back in time (the silent frame after a frame with a lag).
        let at = self.frames.back().map_or(at, |last| at.max(last.at));
        if self.frames.len() >= HISTORY {
            if let Some(old) = self.frames.pop_front() {
                self.spare.push(old.heights);
            }
        }
        let mut v = self.spare.pop().unwrap_or_default();
        v.clear();
        v.extend_from_slice(heights);
        self.frames.push_back(Timed {
            at,
            captured_ns,
            lag,
            heights: v,
        });
    }

    /// Forget every frame (a new connection, another band count).
    pub fn clear(&mut self) {
        while let Some(f) = self.frames.pop_front() {
            self.spare.push(f.heights);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// The newest frame's place on the time line and its lag.
    pub fn newest(&self) -> Option<(Instant, Option<Duration>)> {
        self.frames.back().map(|f| (f.at, f.lag))
    }

    /// The heights at audio time `t` into `out`: between the two frames
    /// around it, interpolated linearly. Before the oldest frame the
    /// oldest, after the newest the newest. False with no frame at all.
    pub fn at(&self, t: Instant, out: &mut Vec<f32>) -> bool {
        let Some(newest) = self.frames.back() else {
            return false;
        };
        out.resize(newest.heights.len(), 0.0);
        if t >= newest.at {
            out.copy_from_slice(&newest.heights);
            return true;
        }
        let mut later = newest;
        for earlier in self.frames.iter().rev().skip(1) {
            if earlier.at <= t {
                let span = later.at.saturating_duration_since(earlier.at).as_secs_f32();
                let u = if span > 0.0 {
                    (t.saturating_duration_since(earlier.at).as_secs_f32() / span).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                for ((o, a), b) in out.iter_mut().zip(&earlier.heights).zip(&later.heights) {
                    *o = a + (b - a) * u;
                }
                return true;
            }
            later = earlier;
        }
        let n = out.len().min(later.heights.len());
        out[..n].copy_from_slice(&later.heights[..n]);
        true
    }
}

/// The motion of one spectrum (one channel), free of I/O. Each repaint
/// calls [`Glide::step`] with the heights at its audio time and the real
/// time since the last repaint.
///
/// Three stages, per bar: a light blur with the neighbours (noise in one
/// band is not music); an adaptive settle, which follows big changes almost
/// at once and lets small ones drift over a few hundred milliseconds, so a
/// beat is immediate and the analysis' flicker is calm; then a fast attack
/// for rising bars and gravity for falling ones. Peak caps hold for
/// [`Glide::set_peak_hold`] and then fall with gravity too.
#[derive(Clone, Debug)]
pub struct Glide {
    motion: Motion,
    target: Vec<f32>,
    settled: Vec<f32>,
    shown: Vec<f32>,
    fall: Vec<f32>,
    peaks: Vec<f32>,
    peak_fall: Vec<f32>,
    hold: Vec<f32>,
    peak_hold: f32,
    /// The next step starts from flat bars after a pause.
    resume: bool,
}

impl Default for Glide {
    fn default() -> Self {
        Self::new(Smoothing::Calm.motion())
    }
}

impl Glide {
    /// Values closer than this have arrived.
    pub const EPSILON: f32 = 0.002;
    /// The step used for the first picture after a pause.
    const RESUME_DT: f32 = 1.0 / 60.0;

    pub fn new(motion: Motion) -> Self {
        Self {
            motion,
            target: Vec::new(),
            settled: Vec::new(),
            shown: Vec::new(),
            fall: Vec::new(),
            peaks: Vec::new(),
            peak_fall: Vec::new(),
            hold: Vec::new(),
            peak_hold: 0.45,
            resume: true,
        }
    }

    pub fn motion(&self) -> Motion {
        self.motion
    }

    pub fn set_motion(&mut self, motion: Motion) {
        self.motion = motion;
    }

    /// How long a peak cap stays up before it falls (seconds).
    pub fn set_peak_hold(&mut self, secs: f32) {
        self.peak_hold = secs.max(0.0);
    }

    pub fn shown(&self) -> &[f32] {
        &self.shown
    }

    pub fn peaks(&self) -> &[f32] {
        &self.peaks
    }

    pub fn len(&self) -> usize {
        self.shown.len()
    }

    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    fn resize(&mut self, n: usize) {
        for v in [
            &mut self.target,
            &mut self.settled,
            &mut self.shown,
            &mut self.fall,
            &mut self.peaks,
            &mut self.peak_fall,
            &mut self.hold,
        ] {
            v.clear();
            v.resize(n, 0.0);
        }
        self.resume = true;
    }

    /// Every bar flat (a pause); the next step eases up from there.
    pub fn flat(&mut self) {
        let n = self.shown.len();
        self.resize(n);
    }

    /// Move towards `heights` (0..1 per bar) over `dt` seconds. True when
    /// nothing moves any more (bars and caps), so the repaint can wait for
    /// new sound.
    pub fn step(&mut self, heights: &[f32], dt: f32) -> bool {
        let n = heights.len();
        if n != self.shown.len() {
            self.resize(n);
        }
        if n == 0 {
            return true;
        }
        let m = self.motion;
        let dt = if std::mem::take(&mut self.resume) {
            Self::RESUME_DT
        } else {
            dt.clamp(0.0005, 0.1)
        };
        for i in 0..n {
            let left = heights[i.saturating_sub(1)];
            let right = heights[(i + 1).min(n - 1)];
            self.target[i] = heights[i] * (1.0 - m.blur) + 0.5 * (left + right) * m.blur;
        }
        let attack = 1.0 - (-dt / m.attack.max(1e-4)).exp();
        let mut still = true;
        for i in 0..n {
            let target = self.target[i];
            let settled = &mut self.settled[i];
            if m.settle_fast > 0.0 {
                let d = target - *settled;
                let x = d / m.settle_width.max(1e-3);
                let tau = m.settle_fast + (m.settle_slow - m.settle_fast) * (-x * x).exp();
                *settled += d * (1.0 - (-dt / tau).exp());
                if (target - *settled).abs() < Self::EPSILON {
                    *settled = target;
                } else {
                    still = false;
                }
            } else {
                *settled = target;
            }
            let goal = *settled;
            let shown = &mut self.shown[i];
            if goal >= *shown {
                self.fall[i] = 0.0;
                *shown += (goal - *shown) * attack;
                if goal - *shown < Self::EPSILON {
                    *shown = goal;
                } else {
                    still = false;
                }
            } else {
                self.fall[i] += m.gravity * dt;
                *shown = (*shown - self.fall[i] * dt).max(goal);
                if *shown - goal < Self::EPSILON {
                    *shown = goal;
                    self.fall[i] = 0.0;
                } else {
                    still = false;
                }
            }
            if *shown < 0.002 && goal < 0.002 {
                *shown = 0.0;
            }
            let shown = *shown;
            let p = &mut self.peaks[i];
            if shown >= *p {
                *p = shown;
                self.hold[i] = self.peak_hold;
                self.peak_fall[i] = 0.0;
            } else if self.hold[i] > 0.0 {
                self.hold[i] -= dt;
                still = false;
            } else {
                self.peak_fall[i] += m.gravity * 0.6 * dt;
                *p = (*p - self.peak_fall[i] * dt).max(shown);
                if *p - shown < Self::EPSILON {
                    *p = shown;
                } else {
                    still = false;
                }
            }
        }
        still
    }
}

/// The presentation delay: how far behind the newest captured sound the
/// picture runs. It is the largest recent lag between a frame's newest
/// sample and its arrival plus a margin, so the frame after a shown moment
/// has usually arrived and the motion is interpolated. It rises at once and
/// comes down by half a millisecond a second, too little to see.
#[derive(Clone, Copy, Debug)]
pub struct Delay {
    secs: f32,
}

impl Default for Delay {
    fn default() -> Self {
        Self::new()
    }
}

impl Delay {
    const MARGIN: f32 = 0.003;
    const DRIFT: f32 = 0.0005;
    const MAX: f32 = 0.06;

    pub fn new() -> Self {
        Self {
            secs: 0.002 + Self::MARGIN,
        }
    }

    pub fn get(&self) -> Duration {
        Duration::from_secs_f32(self.secs)
    }

    /// A frame arrived `lag` after its newest sample; `dt` seconds passed
    /// since the last update.
    pub fn update(&mut self, lag: Option<Duration>, dt: f32) {
        let want = lag.map_or(0.0, |l| l.as_secs_f32() + Self::MARGIN);
        self.secs = want.max(self.secs - Self::DRIFT * dt).clamp(0.0, Self::MAX);
    }
}

/// The even repaint clock: one `period` after the last due time. A repaint
/// before that keeps the clock; one that fell a whole interval behind
/// starts it again from now.
pub fn next_due(due: Option<Instant>, now: Instant, period: Duration) -> Instant {
    match due {
        Some(due) if due > now + Duration::from_millis(2) => due,
        Some(due) if due + period > now => due + period,
        _ => now + period,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f32 = 1.0 / 60.0;

    #[test]
    fn smoothing_parses_and_defaults_to_calm() {
        assert_eq!(Smoothing::default(), Smoothing::Calm);
        for s in Smoothing::ALL {
            assert_eq!(Smoothing::parse(s.as_str()), Some(s));
        }
        assert_eq!(Smoothing::parse(" Direct "), Some(Smoothing::Direct));
        assert_eq!(Smoothing::parse("wild"), None);
    }

    #[test]
    fn history_interpolates_on_capture_time_and_drops_duplicates() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut h = History::new();
        let mut out = Vec::new();
        assert!(!h.at(t0, &mut out));
        h.push(t0 + ms(10), 1_000, Some(ms(10)), &[0.0, 1.0]);
        h.push(t0 + ms(30), 2_000, Some(ms(10)), &[1.0, 0.0]);
        // A duplicate (same capture time) replaces the newest frame.
        h.push(t0 + ms(40), 2_000, Some(ms(20)), &[0.5, 0.5]);
        assert!(h.at(t0 + ms(10), &mut out));
        assert!((out[0] - 0.25).abs() < 1e-3, "{out:?}");
        assert!((out[1] - 0.75).abs() < 1e-3, "{out:?}");
        h.at(t0 + ms(100), &mut out);
        assert_eq!(out, vec![0.5, 0.5]);
        h.at(t0, &mut out);
        assert_eq!(out, vec![0.0, 1.0]);
        for i in 0..40u64 {
            h.push(t0 + ms(50 + i), 3_000 + i, None, &[0.0, 0.0]);
        }
        assert_eq!(h.frames.len(), HISTORY);
    }

    #[test]
    fn the_delay_covers_the_largest_recent_lag_and_drifts_down_slowly() {
        let mut d = Delay::new();
        d.update(Some(Duration::from_millis(12)), FRAME);
        assert!((d.get().as_secs_f32() - 0.015).abs() < 1e-4);
        d.update(Some(Duration::from_millis(2)), 1.0);
        assert!((d.get().as_secs_f32() - 0.0145).abs() < 1e-4);
        d.update(Some(Duration::from_secs(1)), FRAME);
        assert!(d.get().as_secs_f32() <= 0.06 + 1e-6);
    }

    #[test]
    fn the_glide_rises_fast_falls_with_gravity_and_comes_to_rest() {
        let mut g = Glide::new(Motion {
            blur: 0.0,
            ..Smoothing::Calm.motion()
        });
        let up = [1.0f32; 8];
        let mut n = 0;
        while g.shown()[..].first().copied().unwrap_or(0.0) < 0.9 {
            g.step(&up, FRAME);
            n += 1;
            assert!(n < 10, "a beat rises within a few frames");
        }
        let down = [0.0f32; 8];
        let mut prev = g.shown()[0];
        let mut last_drop = 0.0;
        let mut accelerating = true;
        for _ in 0..10 {
            g.step(&down, FRAME);
            let drop = prev - g.shown()[0];
            if g.shown()[0] > 0.0 && drop + 1e-4 < last_drop {
                accelerating = false;
            }
            last_drop = drop;
            prev = g.shown()[0];
        }
        assert!(accelerating);
        let mut n = 0;
        while !g.step(&down, FRAME) {
            n += 1;
            assert!(n < 600, "comes to rest");
        }
        assert!(g.shown().iter().all(|v| *v == 0.0));
        assert!(g.peaks().iter().all(|v| *v == 0.0));
    }

    #[test]
    fn calm_settles_flicker_but_not_beats() {
        let flicker = |s: Smoothing| {
            let mut g = Glide::new(s.motion());
            let mut moves = 0.0;
            let mut prev = 0.0;
            for i in 0..240 {
                let v = 0.5 + if i % 2 == 0 { 0.03 } else { -0.03 };
                g.step(&[v; 16], FRAME);
                if i > 120 {
                    moves += (g.shown()[8] - prev).abs();
                }
                prev = g.shown()[8];
            }
            moves
        };
        assert!(flicker(Smoothing::Calm) < flicker(Smoothing::Balanced));
        assert!(flicker(Smoothing::Calm) < flicker(Smoothing::Direct));
        let mut g = Glide::new(Smoothing::Calm.motion());
        g.step(&[0.0; 16], FRAME);
        for _ in 0..4 {
            g.step(&[1.0; 16], FRAME);
        }
        assert!(g.shown()[8] > 0.8, "a beat is immediate: {}", g.shown()[8]);
    }

    #[test]
    fn the_glide_moves_the_same_at_any_repaint_rate() {
        let run = |fps: f32| {
            let mut g = Glide::new(Smoothing::Calm.motion());
            g.step(&[0.0; 4], 1.0 / fps);
            for _ in 0..(fps as usize / 2) {
                g.step(&[0.8; 4], 1.0 / fps);
            }
            for _ in 0..(fps as usize / 5) {
                g.step(&[0.0; 4], 1.0 / fps);
            }
            g.shown()[1]
        };
        assert!((run(30.0) - run(144.0)).abs() < 0.05);
    }

    #[test]
    fn the_repaint_clock_is_even_and_restarts_when_far_behind() {
        let t0 = Instant::now();
        let p = Duration::from_micros(16_667);
        let d1 = next_due(None, t0, p);
        assert_eq!(d1, t0 + p);
        // Woken a little late: the clock keeps its phase.
        let d2 = next_due(Some(d1), d1 + Duration::from_micros(300), p);
        assert_eq!(d2, d1 + p);
        // Woken early for something else: the due time stays.
        assert_eq!(next_due(Some(d2), d1 + Duration::from_millis(5), p), d2);
        // Far behind: from now.
        let late = d2 + Duration::from_millis(50);
        assert_eq!(next_due(Some(d2), late, p), late + p);
    }
}
