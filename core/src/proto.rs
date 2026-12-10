//! The wire format between the NIRUAUVI service and its consumers.
//!
//! One Unix stream socket per consumer. Every message is little endian and
//! starts with a four byte magic. docs/PROTOCOL.md describes the same thing
//! for programs that do not use this crate.
//!
//! Consumer to service, a [`Hello`] (16 bytes), at the start and again
//! whenever the consumer wants other parameters:
//!
//! ```text
//! 0  4  magic "NAV1"
//! 4  2  bands per channel (0..=512; 0 = levels only)
//! 6  1  frames per second (1..=240)
//! 7  1  flags: 1 stereo, 2 raw (no auto sensitivity), 4 wave
//! 8  2  lowest frequency in Hz (0 = 40)
//! 10 2  highest frequency in Hz (0 = 16000)
//! 12 2  wave points per channel (0 = 256, used with flag 4)
//! 14 2  reserved, 0
//! ```
//!
//! Service to consumer, a [`Frame`]:
//!
//! ```text
//! 0  4  magic "NAF1"
//! 4  4  sequence number
//! 8  8  capture time of the newest sample, CLOCK_MONOTONIC nanoseconds
//! 16 1  flags: 1 silent (all zero; no frames follow until sound returns),
//!          2 stereo, 4 wave
//! 17 1  channels (1 or 2)
//! 18 2  bands per channel (B)
//! 20 2  wave points per channel (W, 0 without flag 4)
//! 22 2  reserved, 0
//! 24    per channel: RMS level u16, peak level u16 (0..65535 = 0..full scale)
//!       per channel: B band values u16 (0..65535 = 0..1, display height)
//!       per channel: W wave samples i16
//! ```
//!
//! A frame is `24 + 4*C + 2*B*C + 2*W*C` bytes: 288 bytes for 64 stereo
//! bands. The service sends frames at the consumer's rate while there is
//! sound, one silent frame when it goes quiet and nothing after that.

pub const HELLO_MAGIC: [u8; 4] = *b"NAV1";
pub const FRAME_MAGIC: [u8; 4] = *b"NAF1";
pub const HELLO_LEN: usize = 16;
pub const FRAME_HEADER: usize = 24;
pub const MAX_BANDS: u16 = 512;
pub const MAX_WAVE: u16 = 2048;
pub const DEFAULT_LOW_HZ: u16 = 40;
pub const DEFAULT_HIGH_HZ: u16 = 16000;
pub const DEFAULT_WAVE: u16 = 256;

pub const HELLO_STEREO: u8 = 1;
pub const HELLO_RAW: u8 = 2;
pub const HELLO_WAVE: u8 = 4;

pub const FRAME_SILENT: u8 = 1;
pub const FRAME_STEREO: u8 = 2;
pub const FRAME_WAVE: u8 = 4;

/// What a consumer asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
    pub bands: u16,
    pub fps: u8,
    pub stereo: bool,
    pub raw: bool,
    pub wave: bool,
    pub low_hz: u16,
    pub high_hz: u16,
    pub wave_points: u16,
}

impl Default for Hello {
    fn default() -> Self {
        Hello {
            bands: 64,
            fps: 60,
            stereo: true,
            raw: false,
            wave: false,
            low_hz: DEFAULT_LOW_HZ,
            high_hz: DEFAULT_HIGH_HZ,
            wave_points: DEFAULT_WAVE,
        }
    }
}

impl Hello {
    pub fn encode(&self) -> [u8; HELLO_LEN] {
        let mut b = [0u8; HELLO_LEN];
        b[0..4].copy_from_slice(&HELLO_MAGIC);
        b[4..6].copy_from_slice(&self.bands.to_le_bytes());
        b[6] = self.fps;
        b[7] = ((self.stereo as u8) * HELLO_STEREO)
            | ((self.raw as u8) * HELLO_RAW)
            | ((self.wave as u8) * HELLO_WAVE);
        b[8..10].copy_from_slice(&self.low_hz.to_le_bytes());
        b[10..12].copy_from_slice(&self.high_hz.to_le_bytes());
        b[12..14].copy_from_slice(&self.wave_points.to_le_bytes());
        b
    }

    /// Parse and clamp a hello. `None` for a wrong magic.
    pub fn decode(b: &[u8]) -> Option<Hello> {
        if b.len() < HELLO_LEN || b[0..4] != HELLO_MAGIC {
            return None;
        }
        let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let mut low = u16_at(8);
        let mut high = u16_at(10);
        if low == 0 {
            low = DEFAULT_LOW_HZ;
        }
        if high == 0 {
            high = DEFAULT_HIGH_HZ;
        }
        let low = low.clamp(10, 20000);
        let high = high.clamp(low + 10, 22000);
        let mut wave_points = u16_at(12);
        if wave_points == 0 {
            wave_points = DEFAULT_WAVE;
        }
        Some(Hello {
            bands: u16_at(4).min(MAX_BANDS),
            fps: b[6].clamp(1, 240),
            stereo: b[7] & HELLO_STEREO != 0,
            raw: b[7] & HELLO_RAW != 0,
            wave: b[7] & HELLO_WAVE != 0,
            low_hz: low,
            high_hz: high,
            wave_points: wave_points.clamp(16, MAX_WAVE),
        })
    }

    pub fn channels(&self) -> usize {
        if self.stereo {
            2
        } else {
            1
        }
    }
}

/// One picture's worth of analysis.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub seq: u32,
    /// CLOCK_MONOTONIC nanoseconds of the newest sample analysed.
    pub captured_ns: u64,
    pub silent: bool,
    pub channels: usize,
    pub bands_per_channel: usize,
    pub wave_points: usize,
    /// RMS level per channel, 0..1 of full scale.
    pub rms: Vec<f32>,
    /// Peak level per channel, 0..1 of full scale.
    pub peak: Vec<f32>,
    /// `channels * bands_per_channel` heights, channel after channel.
    pub bands: Vec<f32>,
    /// `channels * wave_points` samples (-1..1), channel after channel.
    pub wave: Vec<f32>,
}

impl Frame {
    pub fn len_for(channels: usize, bands: usize, wave: usize) -> usize {
        FRAME_HEADER + 4 * channels + 2 * bands * channels + 2 * wave * channels
    }

    /// The bands of one channel (0 = left or mono).
    pub fn channel(&self, c: usize) -> &[f32] {
        let b = self.bands_per_channel;
        let s = (c * b).min(self.bands.len());
        &self.bands[s..(s + b).min(self.bands.len())]
    }

    pub fn wave_of(&self, c: usize) -> &[f32] {
        let w = self.wave_points;
        let s = (c * w).min(self.wave.len());
        &self.wave[s..(s + w).min(self.wave.len())]
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.clear();
        let c = self.channels;
        out.extend_from_slice(&FRAME_MAGIC);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.captured_ns.to_le_bytes());
        let flags = ((self.silent as u8) * FRAME_SILENT)
            | (((c == 2) as u8) * FRAME_STEREO)
            | (((self.wave_points > 0) as u8) * FRAME_WAVE);
        out.push(flags);
        out.push(c as u8);
        out.extend_from_slice(&(self.bands_per_channel as u16).to_le_bytes());
        out.extend_from_slice(&(self.wave_points as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        for ch in 0..c {
            out.extend_from_slice(
                &unit_u16(self.rms.get(ch).copied().unwrap_or(0.0)).to_le_bytes(),
            );
            out.extend_from_slice(
                &unit_u16(self.peak.get(ch).copied().unwrap_or(0.0)).to_le_bytes(),
            );
        }
        for i in 0..c * self.bands_per_channel {
            out.extend_from_slice(
                &unit_u16(self.bands.get(i).copied().unwrap_or(0.0)).to_le_bytes(),
            );
        }
        for i in 0..c * self.wave_points {
            let s = self.wave.get(i).copied().unwrap_or(0.0).clamp(-1.0, 1.0);
            out.extend_from_slice(&((s * 32767.0).round() as i16).to_le_bytes());
        }
    }

    /// The total length of the frame whose header is `h`, or `None` when the
    /// header is not a frame header.
    pub fn length_from_header(h: &[u8]) -> Option<usize> {
        if h.len() < FRAME_HEADER || h[0..4] != FRAME_MAGIC {
            return None;
        }
        let c = h[17] as usize;
        if !(1..=2).contains(&c) {
            return None;
        }
        let b = u16::from_le_bytes([h[18], h[19]]) as usize;
        let w = u16::from_le_bytes([h[20], h[21]]) as usize;
        if b > MAX_BANDS as usize || w > MAX_WAVE as usize {
            return None;
        }
        Some(Frame::len_for(c, b, w))
    }

    /// Decode a whole frame (header included) into `self`, reusing its
    /// vectors. False for a malformed frame.
    pub fn decode_into(&mut self, b: &[u8]) -> bool {
        let Some(len) = Frame::length_from_header(b) else {
            return false;
        };
        if b.len() < len {
            return false;
        }
        let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        self.seq = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        let mut t = [0u8; 8];
        t.copy_from_slice(&b[8..16]);
        self.captured_ns = u64::from_le_bytes(t);
        self.silent = b[16] & FRAME_SILENT != 0;
        self.channels = b[17] as usize;
        self.bands_per_channel = u16_at(18) as usize;
        self.wave_points = u16_at(20) as usize;
        let c = self.channels;
        self.rms.clear();
        self.peak.clear();
        let mut i = FRAME_HEADER;
        for _ in 0..c {
            self.rms.push(u16_at(i) as f32 / 65535.0);
            self.peak.push(u16_at(i + 2) as f32 / 65535.0);
            i += 4;
        }
        self.bands.clear();
        for _ in 0..c * self.bands_per_channel {
            self.bands.push(u16_at(i) as f32 / 65535.0);
            i += 2;
        }
        self.wave.clear();
        for _ in 0..c * self.wave_points {
            self.wave
                .push(i16::from_le_bytes([b[i], b[i + 1]]) as f32 / 32767.0);
            i += 2;
        }
        true
    }
}

fn unit_u16(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0).round() as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_round_trips_and_clamps() {
        let h = Hello {
            bands: 48,
            fps: 30,
            stereo: true,
            raw: false,
            wave: true,
            low_hz: 50,
            high_hz: 12000,
            wave_points: 128,
        };
        assert_eq!(Hello::decode(&h.encode()), Some(h));
        let mut b = h.encode();
        b[4..6].copy_from_slice(&9999u16.to_le_bytes());
        b[6] = 0;
        b[8..10].copy_from_slice(&0u16.to_le_bytes());
        let d = Hello::decode(&b).unwrap();
        assert_eq!(d.bands, MAX_BANDS);
        assert_eq!(d.fps, 1);
        assert_eq!(d.low_hz, DEFAULT_LOW_HZ);
        assert_eq!(Hello::decode(b"XXXX000000000000"), None);
    }

    #[test]
    fn frame_round_trips() {
        let f = Frame {
            seq: 7,
            captured_ns: 123_456_789,
            silent: false,
            channels: 2,
            bands_per_channel: 3,
            wave_points: 2,
            rms: vec![0.5, 0.25],
            peak: vec![1.0, 0.0],
            bands: vec![0.0, 0.5, 1.0, 0.1, 0.2, 0.3],
            wave: vec![-1.0, 1.0, 0.0, 0.5],
        };
        let mut b = Vec::new();
        f.encode_into(&mut b);
        assert_eq!(b.len(), Frame::len_for(2, 3, 2));
        assert_eq!(Frame::length_from_header(&b), Some(b.len()));
        let mut g = Frame::default();
        assert!(g.decode_into(&b));
        assert_eq!(g.seq, 7);
        assert_eq!(g.captured_ns, 123_456_789);
        assert_eq!(g.channel(1).len(), 3);
        for (a, b) in f.bands.iter().zip(&g.bands) {
            assert!((a - b).abs() < 1e-4);
        }
        for (a, b) in f.wave.iter().zip(&g.wave) {
            assert!((a - b).abs() < 1e-4);
        }
        assert!((g.rms[1] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn sixty_four_stereo_bands_are_small() {
        assert_eq!(Frame::len_for(2, 64, 0), 288);
    }

    #[test]
    fn rejects_garbage_headers() {
        assert_eq!(Frame::length_from_header(&[0u8; 24]), None);
        let mut h = [0u8; 24];
        h[0..4].copy_from_slice(&FRAME_MAGIC);
        h[17] = 3;
        assert_eq!(Frame::length_from_header(&h), None);
    }
}
