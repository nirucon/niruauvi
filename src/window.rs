//! The X11 window (NIRUKIT shell): the picture is kept between frames
//! ([`Scene`]); each frame redraws only what moved, and only those
//! rectangles go to the X server through shared memory. Pictures come on
//! the engine's even clock while anything moves; in silence the loop
//! sleeps.

use crate::config::{self, Config};
use crate::engine::{monotonic_ns, Engine};
use crate::render::{draw, Colors, Pixels, Style};
use crate::scene::Scene;
use nirukit::canvas::Rect;
use nirukit::keys::{Help, Keymap, Standard};
use nirukit::look::{self, Tone};
use nirukit::shell::{App, Frame, KeyEv, Mouse, Redraw};
use nirukit::text::Text;
use nirukit::theme::Theme;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum K {
    Help,
    Close,
    Quit,
    Next,
    Prev,
    Style(u8),
    Peaks,
    Fullscreen,
}

pub fn keymap() -> Keymap<K> {
    Keymap::new()
        .standard(Standard {
            help: K::Help,
            close: K::Close,
            quit: Some(K::Quit),
            close_window: None,
            find: None,
        })
        .section("Styles")
        .bind("s, Tab, Right", K::Next, "The next style")
        .bind("Shift+S, ~Shift+Tab, Left", K::Prev, "The previous style")
        .bind("1", K::Style(0), "Bars")
        .bind(
            "2",
            K::Style(1),
            "Stereo mirror: left channel left, right channel right",
        )
        .bind("3", K::Style(2), "Scope: the waveform of both channels")
        .bind("4", K::Style(3), "Radial")
        .bind("5", K::Style(4), "Noir: one calm line")
        .section("Picture")
        .bind("c", K::Peaks, "Peak caps on or off")
        .bind("f, F11", K::Fullscreen, "Full screen on or off")
}

pub struct Win {
    engine: Engine,
    keys: Keymap<K>,
    help: Help,
    scene: Scene,
    colors: Colors,
    /// An overlay (help, a toast, a status) was on the last picture: the
    /// next one is drawn whole.
    overlay: bool,
    w: i32,
    h: i32,
    quit: bool,
    fullscreen: Option<bool>,
    is_full: bool,
    toast: Option<(String, Instant)>,
    title: String,
}

impl Win {
    pub fn new(cfg: &Config) -> Win {
        let engine = Engine::new(cfg, cfg.style);
        Win {
            title: format!("NIRUAUVI · {}", cfg.style.label()),
            engine,
            keys: keymap(),
            help: Help::default(),
            scene: Scene::new(),
            overlay: false,
            colors: Colors::from_theme(0x0f0f10, 0xe5e5e5, 0xa8a8a8, 0x5a5a60, 0x2a2a2d),
            w: 1,
            h: 1,
            quit: false,
            fullscreen: None,
            is_full: false,
            toast: None,
        }
    }

    /// How much of the window the next picture covers: all of it while an
    /// overlay is up (and once after), else only what changed.
    fn redraw(&mut self) -> Redraw {
        let now = self.help.open || self.toast.is_some() || self.engine.status.is_some();
        let r = if now || self.overlay {
            Redraw::Full
        } else {
            Redraw::Partial
        };
        self.overlay = now;
        r
    }

    fn set_style(&mut self, s: Style) {
        self.engine.set_style(s);
        config::remember(s);
        self.title = format!("NIRUAUVI · {}", s.label());
        self.toast = Some((
            s.label().to_string(),
            Instant::now() + Duration::from_millis(1400),
        ));
    }
}

impl App for Win {
    fn paint(&mut self, f: &mut Frame) {
        f.cv.blit(Rect::new(0, 0, self.w, self.h), &self.scene.px.px);
        let all = Rect::new(0, 0, self.w, self.h);
        if let Some(msg) = self.engine.status.clone() {
            look::toast(f, all, &msg, Tone::Error);
        } else if let Some((msg, until)) = self.toast.clone() {
            if Instant::now() < until {
                look::toast(f, all, &msg, Tone::Info);
            }
        }
        self.help.paint(f, all, "NIRUAUVI", &self.keys);
    }

    fn dirty(&mut self, out: &mut Vec<Rect>) {
        out.extend(
            self.scene
                .damage
                .iter()
                .map(|a| Rect::new(a.x0, a.y0, a.x1 - a.x0, a.y1 - a.y0)),
        );
    }

    fn resize(&mut self, w: i32, h: i32) {
        self.w = w.max(1);
        self.h = h.max(1);
        self.scene.resize(self.w, self.h);
        self.engine.set_style(self.engine.style);
    }

    fn prepare(&mut self, _text: &mut Text, theme: &Theme) {
        let p = &theme.palette;
        self.colors = Colors::from_theme(p.background, p.foreground, p.muted, p.accent, p.border);
        let started = monotonic_ns();
        let moving = self.engine.step();
        let view = self.engine.view(look::scale());
        let glowing = self.scene.draw(self.engine.style, &view, &self.colors);
        self.engine.schedule(moving || glowing);
        self.engine.traced(started, monotonic_ns());
    }

    fn key(&mut self, k: &KeyEv) -> Redraw {
        if self.help.key(k) {
            return Redraw::Full;
        }
        match self.keys.lookup(k) {
            Some(K::Help) => self.help.toggle(),
            Some(K::Close) => {
                if self.is_full {
                    self.is_full = false;
                    self.fullscreen = Some(false);
                } else {
                    self.quit = true;
                }
            }
            Some(K::Quit) => self.quit = true,
            Some(K::Next) => self.set_style(self.engine.style.next()),
            Some(K::Prev) => self.set_style(self.engine.style.prev()),
            Some(K::Style(i)) => self.set_style(Style::ALL[i as usize]),
            Some(K::Peaks) => {
                self.engine.peaks = !self.engine.peaks;
                let msg = if self.engine.peaks {
                    "Peak caps on"
                } else {
                    "Peak caps off"
                };
                self.toast = Some((msg.into(), Instant::now() + Duration::from_millis(1200)));
            }
            Some(K::Fullscreen) => {
                self.is_full = !self.is_full;
                self.fullscreen = Some(self.is_full);
            }
            None => return Redraw::None,
        }
        Redraw::Full
    }

    fn mouse(&mut self, m: Mouse) -> Redraw {
        if self.help.mouse(m) {
            return Redraw::Full;
        }
        Redraw::None
    }

    fn poll(&mut self) -> Redraw {
        Redraw::None
    }

    fn next_tick(&self) -> Option<Instant> {
        let toast = self.toast.as_ref().map(|t| t.1);
        match (self.engine.next_tick(), toast) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn tick(&mut self) -> Redraw {
        self.engine.tick();
        if self.toast.as_ref().is_some_and(|t| Instant::now() >= t.1) {
            self.toast = None;
        }
        self.overlay = true;
        Redraw::Full
    }

    fn visible(&mut self, _v: bool) {}

    fn title(&self) -> &str {
        &self.title
    }

    fn wants_quit(&self) -> bool {
        self.quit
    }

    fn take_fullscreen(&mut self) -> Option<bool> {
        self.fullscreen.take()
    }

    fn logical_size(&self) -> bool {
        true
    }

    fn wake_fd(&self) -> Option<i32> {
        Some(self.engine.wake_fd())
    }

    fn fd_ready(&mut self) -> Redraw {
        if self.engine.woke() {
            self.redraw()
        } else {
            Redraw::None
        }
    }
}

pub fn icons(p: &nirukit::theme::Palette) -> nirukit::shell::Icons {
    let mut out = Vec::new();
    for size in [16i32, 32, 48, 64] {
        let mut px = Pixels::new(size, size);
        let c = Colors::from_theme(p.background, p.foreground, p.muted, p.accent, p.border);
        px.clear(c.bg);
        let vals = [0.35, 0.7, 1.0, 0.55, 0.8, 0.4];
        let v = crate::render::View {
            left: &vals,
            right: &vals,
            scale: size as f32 / 64.0,
            ..Default::default()
        };
        draw(&mut px, Style::Bars, &v, &c);
        out.push((
            size as u32,
            size as u32,
            px.px.iter().map(|x| 0xff00_0000 | x).collect(),
        ));
    }
    out
}

pub fn run(cfg: &Config, started: Instant) -> Result<(), String> {
    let mut app = Win::new(cfg);
    let opts = nirukit::shell::Opts {
        title: "NIRUAUVI",
        class: "niruauvi\0Niruauvi",
        size: cfg.size.unwrap_or((900, 420)),
        pos: (0, 0),
        min: (200, 120),
        kind: nirukit::x::Kind::Normal,
        icon: icons,
        watch: Vec::new(),
        claim: None,
        conn: None,
    };
    nirukit::shell::run(&mut app, opts, started).map_err(|e| e.to_string())
}
