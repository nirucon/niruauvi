//! Motion: what a consumer draws between and on top of the service's
//! frames. Bars rise with a short attack and fall with gravity (the longer
//! they fall, the faster), peak caps hold and then fall the same way, and
//! the level meters follow VU-like ballistics. Everything is a function of
//! the real time step, so a late frame moves as far as it should instead of
//! stuttering, and [`Bars::step`] says when nothing moves any more so the
//! caller can stop drawing.

/// How bars move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    /// Rise time constant (seconds).
    pub attack: f32,
    /// Fall acceleration in heights per second squared.
    pub gravity: f32,
    /// How long a peak cap stays up (seconds).
    pub peak_hold: f32,
    /// Neighbour spread (0 = none): a bar is at least this fraction of its
    /// neighbour, so the outline is a smooth curve and not a comb.
    pub spread: f32,
}

impl Motion {
    /// Lively: the default for bars and the mirror.
    pub const LIVELY: Motion = Motion {
        attack: 0.025,
        gravity: 3.4,
        peak_hold: 0.45,
        spread: 0.55,
    };
    /// Calm: the lock screen and the Noir style.
    pub const CALM: Motion = Motion {
        attack: 0.09,
        gravity: 1.1,
        peak_hold: 0.9,
        spread: 0.75,
    };
}

/// Values closer than this count as arrived.
const EPSILON: f32 = 0.003;

/// Displayed bars and peak caps.
#[derive(Clone, Debug)]
pub struct Bars {
    pub shown: Vec<f32>,
    pub peaks: Vec<f32>,
    target: Vec<f32>,
    fall: Vec<f32>,
    peak_fall: Vec<f32>,
    hold: Vec<f32>,
    pub motion: Motion,
}

impl Default for Bars {
    fn default() -> Self {
        Bars::new(Motion::LIVELY)
    }
}

impl Bars {
    pub fn new(motion: Motion) -> Self {
        Bars {
            shown: Vec::new(),
            peaks: Vec::new(),
            target: Vec::new(),
            fall: Vec::new(),
            peak_fall: Vec::new(),
            hold: Vec::new(),
            motion,
        }
    }

    pub fn len(&self) -> usize {
        self.shown.len()
    }

    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    fn resize(&mut self, n: usize) {
        self.shown = vec![0.0; n];
        self.peaks = vec![0.0; n];
        self.target = vec![0.0; n];
        self.fall = vec![0.0; n];
        self.peak_fall = vec![0.0; n];
        self.hold = vec![0.0; n];
    }

    /// A new frame's heights become the target (spread applied).
    pub fn set_target(&mut self, values: &[f32]) {
        if values.len() != self.shown.len() {
            self.resize(values.len());
        }
        self.target.copy_from_slice(values);
        let k = self.motion.spread;
        if k > 0.0 && self.target.len() > 2 {
            let n = self.target.len();
            for i in 1..n {
                let v = self.target[i - 1] * k;
                if v > self.target[i] {
                    self.target[i] = v;
                }
            }
            for i in (0..n - 1).rev() {
                let v = self.target[i + 1] * k;
                if v > self.target[i] {
                    self.target[i] = v;
                }
            }
        }
    }

    /// Everything falls to zero (silence).
    pub fn release(&mut self) {
        self.target.iter_mut().for_each(|v| *v = 0.0);
    }

    /// Move by `dt` seconds. True once bars and caps have arrived: no
    /// further picture is needed until the next frame.
    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0005, 0.25);
        let m = self.motion;
        let attack = 1.0 - (-dt / m.attack).exp();
        let mut settled = true;
        for i in 0..self.shown.len() {
            let t = self.target[i];
            let s = &mut self.shown[i];
            if t >= *s {
                self.fall[i] = 0.0;
                if t - *s < EPSILON {
                    *s = t;
                } else {
                    *s += (t - *s) * attack;
                    settled = false;
                }
            } else {
                self.fall[i] += m.gravity * dt;
                *s = (*s - self.fall[i] * dt).max(t);
                if *s - t < EPSILON {
                    *s = t;
                    self.fall[i] = 0.0;
                } else {
                    settled = false;
                }
            }
            let shown = *s;
            let p = &mut self.peaks[i];
            if shown >= *p {
                *p = shown;
                self.hold[i] = m.peak_hold;
                self.peak_fall[i] = 0.0;
            } else if self.hold[i] > 0.0 {
                self.hold[i] -= dt;
                settled = false;
            } else {
                self.peak_fall[i] += m.gravity * 0.6 * dt;
                *p = (*p - self.peak_fall[i] * dt).max(shown);
                if *p - shown < EPSILON {
                    *p = shown;
                } else {
                    settled = false;
                }
            }
        }
        settled
    }
}

/// A level meter needle: VU-like (about 300 ms to 99 %), plus a peak
/// indicator that holds for a second. Values are 0..1 of full scale.
#[derive(Clone, Debug, Default)]
pub struct Meter {
    pub level: f32,
    pub peak: f32,
    target: f32,
    target_peak: f32,
    hold: f32,
}

impl Meter {
    pub fn set(&mut self, rms: f32, peak: f32) {
        self.target = rms;
        self.target_peak = peak;
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0005, 0.25);
        // VU: a critically damped 300 ms rise and fall, approximated.
        let k = 1.0 - (-dt / 0.065).exp();
        self.level += (self.target - self.level) * k;
        if self.target_peak > self.peak || (self.target_peak == self.peak && self.peak > 0.0) {
            self.peak = self.target_peak;
            self.hold = 1.0;
        } else if self.target_peak == self.peak {
            self.hold = 0.0;
        } else if self.hold > 0.0 {
            self.hold -= dt;
        } else {
            self.peak = (self.peak - dt * 0.6).max(self.target_peak);
        }
        (self.level - self.target).abs() < 0.002
            && self.hold <= 0.0
            && self.peak <= self.target_peak + 0.002
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_rise_fast_and_fall_with_gravity() {
        let mut b = Bars::new(Motion {
            spread: 0.0,
            ..Motion::LIVELY
        });
        b.set_target(&[1.0, 0.0]);
        for _ in 0..10 {
            b.step(1.0 / 60.0);
        }
        assert!(b.shown[0] > 0.99, "{}", b.shown[0]);
        b.release();
        b.step(1.0 / 60.0);
        let first = 1.0 - b.shown[0];
        b.step(1.0 / 60.0);
        let second = (1.0 - b.shown[0]) - first;
        assert!(second > first, "falls faster the longer it falls");
        // The cap holds while the bar falls.
        assert!(b.peaks[0] > 0.99);
        let mut n = 0;
        while !b.step(1.0 / 60.0) {
            n += 1;
            assert!(n < 600, "settles");
        }
        assert_eq!(b.shown[0], 0.0);
        assert_eq!(b.peaks[0], 0.0);
    }

    #[test]
    fn motion_does_not_depend_on_the_frame_rate() {
        let run = |fps: f32| {
            let mut b = Bars::new(Motion {
                spread: 0.0,
                ..Motion::LIVELY
            });
            b.set_target(&[1.0]);
            for _ in 0..(fps as usize) {
                b.step(1.0 / fps);
            }
            b.release();
            for _ in 0..(fps as usize / 5) {
                b.step(1.0 / fps);
            }
            b.shown[0]
        };
        assert!((run(30.0) - run(144.0)).abs() < 0.04);
    }

    #[test]
    fn spread_rounds_the_outline() {
        let mut b = Bars::default();
        b.set_target(&[0.0, 0.0, 1.0, 0.0, 0.0]);
        assert!(b.target[1] > 0.5 && b.target[0] > 0.25);
    }

    #[test]
    fn a_meter_settles() {
        let mut m = Meter::default();
        m.set(0.5, 0.8);
        for _ in 0..60 {
            m.step(1.0 / 60.0);
        }
        assert!((m.level - 0.5).abs() < 0.01);
        assert_eq!(m.peak, 0.8);
        m.set(0.0, 0.0);
        let mut n = 0;
        while !m.step(1.0 / 60.0) {
            n += 1;
            assert!(n < 600);
        }
    }
}
