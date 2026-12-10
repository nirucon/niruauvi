//! Analysis: two FFT sizes per channel, log-frequency bands, a level scale
//! that follows the music (auto sensitivity) and the scope picture.
//!
//! The low bands come from a 4096-point FFT (11.7 Hz bins at 48 kHz) so the
//! bass is resolved; everything above [`SPLIT_HZ`] comes from a 1024-point
//! FFT, whose short window answers a drum hit within about 10 ms. Both use a
//! Hann window over the newest samples.
//!
//! A band's power is the power density of its bins times its width, so a
//! band is as tall for pink noise whether it is 4 Hz or 2 kHz wide. Music
//! falls faster than pink above 1 kHz; a gentle tilt there keeps the top
//! end alive. Levels are decibels: auto sensitivity tracks a high percentile
//! of the bands (fast up, slow down, frozen in silence) and places it at
//! [`REFERENCE_AT`] of the height, [`RANGE_DB`] decibels span the display
//! and a soft knee keeps loud passages from pinning at the top.

use realfft::{num_complex::Complex32, RealFftPlanner, RealToComplex};
use std::sync::Arc;

pub const BIG: usize = 4096;
pub const SMALL: usize = 1024;
/// Bands centred below this use the big FFT.
pub const SPLIT_HZ: f32 = 400.0;
/// Decibels between the floor and the reference.
pub const RANGE_DB: f32 = 42.0;
/// Height of the reference level.
pub const REFERENCE_AT: f32 = 0.78;
const KNEE: f32 = 0.86;
const REFERENCE_PERCENTILE: f32 = 0.85;
const REF_ATTACK: f32 = 0.30;
const REF_RELEASE: f32 = 4.0;
/// The quietest reference: near-silent material is not blown up to full
/// height.
const MIN_REFERENCE_DB: f32 = -62.0;
/// Below this (dBFS RMS over a frame) a block counts as silence.
pub const SILENCE_DB: f32 = -72.0;
/// Absolute floor: bands below this are zero whatever the reference.
const FLOOR_DB: f32 = -96.0;
/// The raw scale (no auto sensitivity) maps this range to the height.
const RAW_TOP_DB: f32 = -6.0;
const RAW_SPAN_DB: f32 = 66.0;

/// Power spectra of one channel's newest samples.
pub struct Fft {
    big: Arc<dyn RealToComplex<f32>>,
    small: Arc<dyn RealToComplex<f32>>,
    win_big: Vec<f32>,
    win_small: Vec<f32>,
    in_big: Vec<f32>,
    in_small: Vec<f32>,
    out_big: Vec<Complex32>,
    out_small: Vec<Complex32>,
    scratch: Vec<Complex32>,
    norm_big: f32,
    norm_small: f32,
}

fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())
        .collect()
}

impl Default for Fft {
    fn default() -> Self {
        Self::new()
    }
}

impl Fft {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let big = planner.plan_fft_forward(BIG);
        let small = planner.plan_fft_forward(SMALL);
        let scratch_len = big.get_scratch_len().max(small.get_scratch_len());
        let win_big = hann(BIG);
        let win_small = hann(SMALL);
        // A full-scale sine reads 0 dB: amplitude = 2|X| / sum(window).
        let norm_big = 2.0 / win_big.iter().sum::<f32>();
        let norm_small = 2.0 / win_small.iter().sum::<f32>();
        Fft {
            in_big: big.make_input_vec(),
            in_small: small.make_input_vec(),
            out_big: big.make_output_vec(),
            out_small: small.make_output_vec(),
            big,
            small,
            win_big,
            win_small,
            scratch: vec![Complex32::default(); scratch_len],
            norm_big,
            norm_small,
        }
    }

    /// Power per bin of the newest `BIG` samples (`latest` must hold at
    /// least that many) into `big` (BIG/2+1 bins) and of the newest `SMALL`
    /// into `small`.
    pub fn power(&mut self, latest: &[f32], big: &mut Vec<f32>, small: &mut Vec<f32>) {
        let n = latest.len();
        let tail = &latest[n.saturating_sub(BIG)..];
        let pad = BIG - tail.len();
        for (i, v) in self.in_big.iter_mut().enumerate() {
            *v = if i < pad {
                0.0
            } else {
                tail[i - pad] * self.win_big[i]
            };
        }
        let tail_s = &latest[n.saturating_sub(SMALL)..];
        let pad_s = SMALL - tail_s.len();
        for (i, v) in self.in_small.iter_mut().enumerate() {
            *v = if i < pad_s {
                0.0
            } else {
                tail_s[i - pad_s] * self.win_small[i]
            };
        }
        let _ =
            self.big
                .process_with_scratch(&mut self.in_big, &mut self.out_big, &mut self.scratch);
        let _ = self.small.process_with_scratch(
            &mut self.in_small,
            &mut self.out_small,
            &mut self.scratch,
        );
        big.clear();
        let nb = self.norm_big * self.norm_big;
        big.extend(self.out_big.iter().map(|c| c.norm_sqr() * nb));
        small.clear();
        let ns = self.norm_small * self.norm_small;
        small.extend(self.out_small.iter().map(|c| c.norm_sqr() * ns));
    }
}

#[derive(Clone, Debug)]
struct Band {
    lo: f32,
    hi: f32,
    centre: f32,
    big: bool,
    /// Gain applied to the band's power (the treble tilt).
    weight: f32,
}

/// Log-spaced bands from `low` to `high` Hz.
#[derive(Clone, Debug)]
pub struct BandMap {
    bands: Vec<Band>,
    rate: f32,
}

impl BandMap {
    pub fn new(n: usize, low: f32, high: f32, rate: f32) -> Self {
        let high = high.min(rate * 0.49).max(low * 1.5);
        let ratio = (high / low).ln();
        let edge = |i: usize| low * (ratio * i as f32 / n.max(1) as f32).exp();
        let bands = (0..n)
            .map(|i| {
                let lo = edge(i);
                let hi = edge(i + 1);
                let centre = (lo * hi).sqrt();
                // About +2 dB per octave above 1 kHz.
                let tilt_db = if centre > 1000.0 {
                    2.0 * (centre / 1000.0).log2()
                } else {
                    0.0
                };
                Band {
                    lo,
                    hi,
                    centre,
                    big: centre < SPLIT_HZ,
                    weight: 10f32.powf(tilt_db / 10.0),
                }
            })
            .collect();
        BandMap { bands, rate }
    }

    pub fn len(&self) -> usize {
        self.bands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bands.is_empty()
    }

    pub fn centres(&self) -> impl Iterator<Item = f32> + '_ {
        self.bands.iter().map(|b| b.centre)
    }

    /// Band powers in dB from the two power spectra.
    pub fn levels_db(&self, big: &[f32], small: &[f32], out: &mut Vec<f32>) {
        out.clear();
        for b in &self.bands {
            let (spec, size) = if b.big { (big, BIG) } else { (small, SMALL) };
            let bin_hz = self.rate / size as f32;
            let density = density(spec, bin_hz, b.lo, b.hi, b.centre);
            let p = density * (b.hi - b.lo) * b.weight;
            out.push(10.0 * (p + 1e-14).log10());
        }
    }
}

/// Mean power per Hz between `lo` and `hi`; for a band narrower than a bin
/// the spectrum interpolated at `centre`.
fn density(spec: &[f32], bin_hz: f32, lo: f32, hi: f32, centre: f32) -> f32 {
    if spec.is_empty() {
        return 0.0;
    }
    let last = spec.len() - 1;
    let a = (lo / bin_hz).ceil() as usize;
    let b = ((hi / bin_hz).ceil() as usize).min(last + 1);
    if b > a + 1 {
        let sum: f32 = spec[a.min(last)..b].iter().sum();
        return sum / (b - a) as f32 / bin_hz;
    }
    let x = (centre / bin_hz).clamp(0.0, last as f32);
    let i = x.floor() as usize;
    let j = (i + 1).min(last);
    let t = x - i as f32;
    (spec[i] * (1.0 - t) + spec[j] * t) / bin_hz
}

/// Decibels to display height, with auto sensitivity.
#[derive(Clone, Debug, Default)]
pub struct Leveler {
    reference: Option<f32>,
    sorted: Vec<f32>,
}

impl Leveler {
    /// Map band levels (dB) to heights (0..1). `dt` is the time since the
    /// previous frame; `silent` freezes the reference.
    pub fn level(&mut self, db: &[f32], dt: f32, silent: bool, raw: bool, out: &mut Vec<f32>) {
        out.clear();
        if raw {
            out.extend(db.iter().map(|d| {
                if *d <= FLOOR_DB {
                    0.0
                } else {
                    ((d - (RAW_TOP_DB - RAW_SPAN_DB)) / RAW_SPAN_DB).clamp(0.0, 1.0)
                }
            }));
            return;
        }
        let dt = dt.clamp(0.001, 0.5);
        if !silent && !db.is_empty() {
            self.sorted.clear();
            self.sorted.extend_from_slice(db);
            self.sorted
                .sort_unstable_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let k = ((self.sorted.len() as f32 * REFERENCE_PERCENTILE) as usize)
                .min(self.sorted.len() - 1);
            let r = self.sorted[k];
            let reference = self.reference.get_or_insert(r);
            let tau = if r > *reference {
                REF_ATTACK
            } else {
                REF_RELEASE
            };
            *reference += (r - *reference) * (1.0 - (-dt / tau).exp());
        }
        let reference = self.reference.unwrap_or(-30.0).max(MIN_REFERENCE_DB);
        out.extend(db.iter().map(|d| {
            if silent || *d <= FLOOR_DB {
                return 0.0;
            }
            let mut y = REFERENCE_AT + (d - reference) / RANGE_DB;
            if y > KNEE {
                let room = 1.0 - KNEE;
                y = KNEE + room * (1.0 - (-(y - KNEE) / room).exp());
            }
            y.clamp(0.0, 1.0)
        }));
    }

    pub fn reference(&self) -> Option<f32> {
        self.reference
    }

    pub fn reset(&mut self) {
        self.reference = None;
    }
}

/// RMS and peak (0..1) of a block.
pub fn levels(block: &[f32]) -> (f32, f32) {
    if block.is_empty() {
        return (0.0, 0.0);
    }
    let mut sum = 0.0f64;
    let mut peak = 0.0f32;
    for s in block {
        sum += (*s as f64) * (*s as f64);
        peak = peak.max(s.abs());
    }
    (
        ((sum / block.len() as f64).sqrt() as f32).min(1.0),
        peak.min(1.0),
    )
}

pub fn to_db(level: f32) -> f32 {
    20.0 * (level.max(1e-7)).log10()
}

/// `points` scope samples from the newest audio, started at a rising zero
/// crossing so a steady tone stands still. `span` samples are shown.
pub fn scope(latest: &[f32], span: usize, points: usize, out: &mut Vec<f32>) {
    out.clear();
    let n = latest.len();
    if n < span + 2 || points == 0 {
        out.resize(points, 0.0);
        return;
    }
    // Search the crossing in the sample window just before the shown span.
    let search = span.min(n - span - 1);
    let end = n - span;
    let mut start = end;
    let mut best = 0.0f32;
    for i in (end - search..end).rev() {
        let a = latest[i - 1];
        let b = latest[i];
        if a < 0.0 && b >= 0.0 && b - a > best {
            best = b - a;
            start = i;
        }
    }
    let step = span as f32 / points as f32;
    for p in 0..points {
        let a = start + (p as f32 * step) as usize;
        let b = (start + ((p + 1) as f32 * step) as usize).max(a + 1).min(n);
        let s: f32 = latest[a..b].iter().sum();
        out.push(s / (b - a) as f32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(f: f32, amp: f32, rate: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * f * i as f32 / rate).sin())
            .collect()
    }

    fn band_of(map: &BandMap, f: f32) -> usize {
        map.bands
            .iter()
            .position(|b| f >= b.lo && f < b.hi)
            .unwrap()
    }

    #[test]
    fn a_full_scale_sine_reads_near_zero_db() {
        let mut fft = Fft::new();
        let (mut big, mut small) = (Vec::new(), Vec::new());
        let x = sine(1000.0, 1.0, 48000.0, BIG);
        fft.power(&x, &mut big, &mut small);
        let map = BandMap::new(64, 40.0, 16000.0, 48000.0);
        let mut db = Vec::new();
        map.levels_db(&big, &small, &mut db);
        let k = band_of(&map, 1000.0);
        let top = db.iter().cloned().fold(f32::MIN, f32::max);
        assert_eq!(db[k], top);
        assert!(db[k] > -6.0 && db[k] < 3.0, "{}", db[k]);
    }

    #[test]
    fn tones_land_in_their_own_band() {
        let mut fft = Fft::new();
        let (mut big, mut small) = (Vec::new(), Vec::new());
        let map = BandMap::new(48, 40.0, 16000.0, 48000.0);
        let mut db = Vec::new();
        for f in [60.0, 150.0, 440.0, 2500.0, 9000.0] {
            fft.power(&sine(f, 0.5, 48000.0, BIG), &mut big, &mut small);
            map.levels_db(&big, &small, &mut db);
            let k = band_of(&map, f);
            let best = db
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
                .unwrap()
                .0;
            assert!(best.abs_diff(k) <= 1, "{f} Hz: band {best}, expected {k}");
        }
    }

    #[test]
    fn auto_sensitivity_levels_quiet_and_loud_music_alike() {
        let mut fft = Fft::new();
        let (mut big, mut small) = (Vec::new(), Vec::new());
        let map = BandMap::new(32, 40.0, 16000.0, 48000.0);
        let mut heights = Vec::new();
        let mut mean = |amp: f32| {
            let mut lev = Leveler::default();
            let mut db = Vec::new();
            let mut sum = 0.0;
            for i in 0..200 {
                let x: Vec<f32> = sine(220.0 + i as f32, amp, 48000.0, BIG)
                    .iter()
                    .zip(sine(3000.0, amp * 0.3, 48000.0, BIG))
                    .map(|(a, b)| a + b)
                    .collect();
                fft.power(&x, &mut big, &mut small);
                map.levels_db(&big, &small, &mut db);
                lev.level(&db, 1.0 / 60.0, false, false, &mut heights);
                sum = heights.iter().cloned().fold(0.0, f32::max);
            }
            sum
        };
        let loud = mean(0.8);
        let quiet = mean(0.05);
        assert!((loud - quiet).abs() < 0.05, "{loud} vs {quiet}");
        assert!(loud > 0.7);
    }

    #[test]
    fn silence_is_flat() {
        let mut lev = Leveler::default();
        let mut out = Vec::new();
        lev.level(&[-20.0, -30.0], 0.016, false, false, &mut out);
        lev.level(&[-20.0, -30.0], 0.016, true, false, &mut out);
        assert!(out.iter().all(|v| *v == 0.0));
        lev.level(&[-120.0, -130.0], 0.016, false, true, &mut out);
        assert!(out.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn levels_of_a_sine() {
        let (rms, peak) = levels(&sine(100.0, 0.5, 48000.0, 4800));
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.01);
        assert!((peak - 0.5).abs() < 0.01);
    }

    #[test]
    fn scope_starts_on_a_rising_crossing() {
        let x = sine(480.0, 1.0, 48000.0, 4096);
        let mut a = Vec::new();
        scope(&x[..3000], 1024, 128, &mut a);
        let mut b = Vec::new();
        scope(&x[..3037], 1024, 128, &mut b);
        // A steady tone draws the same picture whatever the read position.
        let diff: f32 = a.iter().zip(&b).map(|(p, q)| (p - q).abs()).sum::<f32>() / 128.0;
        assert!(diff < 0.05, "{diff}");
        assert!(a[0] >= 0.0 && a[0] < 0.35, "{}", a[0]);
    }
}
