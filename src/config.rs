//! `~/.config/niruauvi/config.toml` (every key optional; see
//! config.example.toml) and the remembered style in
//! `~/.local/state/niruauvi/style`.

use crate::render::Style;
use niruauvi_core::glide::Smoothing;
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub style: Style,
    pub fps: u8,
    pub bands: u16,
    pub low_hz: u16,
    pub high_hz: u16,
    pub peaks: bool,
    /// How the bars move: calm, balanced or direct.
    pub smoothing: Smoothing,
    /// Terminal pictures: auto, kitty or text.
    pub terminal: String,
    /// The window's size in logical pixels (`--size WxH`; not in the file).
    pub size: Option<(u16, u16)>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            style: Style::Bars,
            fps: 60,
            bands: 64,
            low_hz: 40,
            high_hz: 16000,
            peaks: true,
            smoothing: Smoothing::Calm,
            terminal: "auto".into(),
            size: None,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct File {
    style: Option<String>,
    fps: Option<u32>,
    bands: Option<u32>,
    low_hz: Option<u32>,
    high_hz: Option<u32>,
    peaks: Option<bool>,
    smoothing: Option<String>,
    terminal: Option<String>,
}

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".config"))
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

pub fn path() -> PathBuf {
    config_home().join("niruauvi/config.toml")
}

fn state_path() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".local/state"))
        .join("niruauvi/style")
}

/// Parse a config text. Problems are warnings; the rest still applies.
pub fn parse(text: &str) -> (Config, Vec<String>) {
    let mut c = Config::default();
    let mut warn = Vec::new();
    let f: File = match toml::from_str(text) {
        Ok(f) => f,
        Err(e) => {
            warn.push(format!("config ignored: {}", e.message()));
            return (c, warn);
        }
    };
    if let Some(s) = f.style {
        match Style::parse(&s) {
            Some(s) => c.style = s,
            None => warn.push(format!("unknown style {s:?}")),
        }
    }
    if let Some(v) = f.fps {
        c.fps = v.clamp(10, 240) as u8;
    }
    if let Some(v) = f.bands {
        c.bands = v.clamp(8, 256) as u16;
    }
    if let Some(v) = f.low_hz {
        c.low_hz = v.clamp(20, 1000) as u16;
    }
    if let Some(v) = f.high_hz {
        c.high_hz = v.clamp(2000, 20000) as u16;
    }
    if let Some(v) = f.peaks {
        c.peaks = v;
    }
    if let Some(v) = f.smoothing {
        match Smoothing::parse(&v) {
            Some(s) => c.smoothing = s,
            None => warn.push(format!(
                "smoothing must be calm, balanced or direct, not {v:?}"
            )),
        }
    }
    if let Some(v) = f.terminal {
        if matches!(v.as_str(), "auto" | "kitty" | "text") {
            c.terminal = v;
        } else {
            warn.push(format!("terminal must be auto, kitty or text, not {v:?}"));
        }
    }
    (c, warn)
}

pub fn load() -> (Config, Vec<String>) {
    let (mut c, w) = match std::fs::read_to_string(path()) {
        Ok(t) => parse(&t),
        Err(_) => (Config::default(), Vec::new()),
    };
    // The style picked last time wins over the file's default.
    if let Some(s) = std::fs::read_to_string(state_path())
        .ok()
        .and_then(|t| Style::parse(t.trim()))
    {
        c.style = s;
    }
    (c, w)
}

pub fn remember(s: Style) {
    let p = state_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, s.name());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_default() {
        assert_eq!(parse("").0, Config::default());
    }

    #[test]
    fn values_are_read_and_clamped() {
        let (c, w) = parse(
            "style = \"noir\"\nfps = 999\nbands = 4\npeaks = false\nsmoothing = \"direct\"\n",
        );
        assert!(w.is_empty());
        assert_eq!(c.smoothing, Smoothing::Direct);
        assert_eq!(c.style, Style::Noir);
        assert_eq!(c.fps, 240);
        assert_eq!(c.bands, 8);
        assert!(!c.peaks);
    }

    #[test]
    fn mistakes_warn() {
        let (c, w) = parse("style = \"disco\"\n");
        assert_eq!(c.style, Style::Bars);
        assert_eq!(w.len(), 1);
        let (_, w) = parse("colour = 1\n");
        assert_eq!(w.len(), 1);
        let (c, w) = parse("smoothing = \"wild\"\n");
        assert_eq!(c.smoothing, Smoothing::Calm);
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn the_example_parses() {
        let (_, w) = parse(include_str!("../config.example.toml"));
        assert!(w.is_empty(), "{w:?}");
    }
}
