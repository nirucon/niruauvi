//! NIRUAUVI: the NIRUX audio visualiser. A window (X11, drawn on the CPU)
//! or a terminal picture of what the desktop plays, from the shared
//! NIRUAUVI service that every visualiser of the suite reads.

// Index loops over a few channels read better than zipped iterators here;
// the pink noise filter's constants are quoted as published.
#![allow(
    clippy::needless_range_loop,
    clippy::too_many_arguments,
    clippy::excessive_precision
)]

mod bench;
mod config;
mod engine;
mod render;
mod scene;
mod term;
mod window;

use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "Usage: niruauvi [--window | --terminal] [--style STYLE] [--fps N] [--size WxH]
                [--smoothing calm|balanced|direct]
       niruauvi levels [--json]
       niruauvi daemon [--detach] [--verbose]
       niruauvi --version | --help

  (no arguments)   a window when started from the desktop, the terminal
                   picture when started in a terminal
  --window, -w     always a window
  --terminal, -t   always the terminal (kitty graphics where the terminal
                   has them, as NIRUTERM and kitty do; text otherwise)
  --style STYLE    bars, mirror, scope, radial or noir
  --fps N          pictures per second while music plays (default 60)
  --size WxH       the window's size (default 900x420)
  --smoothing S    how the bars move: calm (default), balanced or direct
  levels           print the left and right levels once a second (with
                   --json one JSON object per line) until stopped
  daemon           the shared service (started on demand by every consumer,
                   leaves 3 s after the last one); --detach forks it away

Keys: 1-5 or s/Tab pick the style, c peak caps, f full screen,
? help, Esc or q quits.

Settings: ~/.config/niruauvi/config.toml (see config.example.toml).
NIRUAUVI_SOURCE names another capture source than the default sink's
monitor; NIRUAUVI_FRAMES=FILE logs every picture's time.";

fn main() -> ExitCode {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    if has("--version") || has("-V") {
        println!("niruauvi {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if has("--help") || has("-h") {
        println!("NIRUAUVI {}\n{USAGE}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match args.first().map(String::as_str) {
        Some("daemon") => return daemon(&args[1..]),
        Some("bench") => {
            return match bench::main(&args[1..]) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("niruauvi bench: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("levels") => return levels(has("--json")),
        _ => {}
    }
    let (mut cfg, warnings) = config::load();
    for w in &warnings {
        eprintln!("niruauvi: {}: {w}", config::path().display());
    }
    let mut force: Option<bool> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--window" | "-w" => force = Some(true),
            "--terminal" | "-t" => force = Some(false),
            "--style" => {
                i += 1;
                match args.get(i).and_then(|s| render::Style::parse(s)) {
                    Some(s) => cfg.style = s,
                    None => {
                        eprintln!("niruauvi: --style takes bars, mirror, scope, radial or noir");
                        return ExitCode::from(2);
                    }
                }
            }
            "--fps" => {
                i += 1;
                match args.get(i).and_then(|s| s.parse::<u32>().ok()) {
                    Some(n) if (10..=240).contains(&n) => cfg.fps = n as u8,
                    _ => {
                        eprintln!("niruauvi: --fps takes 10 to 240");
                        return ExitCode::from(2);
                    }
                }
            }
            "--smoothing" => {
                i += 1;
                match args
                    .get(i)
                    .and_then(|s| niruauvi_core::glide::Smoothing::parse(s))
                {
                    Some(s) => cfg.smoothing = s,
                    None => {
                        eprintln!("niruauvi: --smoothing takes calm, balanced or direct");
                        return ExitCode::from(2);
                    }
                }
            }
            "--size" => {
                i += 1;
                let parsed = args.get(i).and_then(|s| {
                    let (w, h) = s.split_once('x')?;
                    Some((w.parse::<u16>().ok()?, h.parse::<u16>().ok()?))
                });
                match parsed {
                    Some((w, h)) if w >= 64 && h >= 64 => cfg.size = Some((w, h)),
                    _ => {
                        eprintln!("niruauvi: --size takes WIDTHxHEIGHT, for example 1280x720");
                        return ExitCode::from(2);
                    }
                }
            }
            other => {
                eprintln!("niruauvi: unknown argument: {other} (try --help)");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let window = force.unwrap_or_else(|| {
        let tty = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
        !tty && std::env::var_os("DISPLAY").is_some()
    });
    let r = if window {
        nirukit::app::init("niruauvi");
        window::run(&cfg, started)
    } else if std::io::stdout().is_terminal() {
        term::run(&cfg)
    } else {
        Err("no terminal and no display (DISPLAY is not set)".into())
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("niruauvi: {e}");
            ExitCode::FAILURE
        }
    }
}

fn daemon(args: &[String]) -> ExitCode {
    let detach = args.iter().any(|a| a == "--detach");
    let verbose = args.iter().any(|a| a == "--verbose" || a == "-v");
    let ready_fd = if detach {
        match niruauvi_core::service::detach() {
            Ok(fd) => fd,
            Err(e) => {
                eprintln!("niruauvi: cannot detach: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    let ready: Option<Box<dyn FnOnce()>> = ready_fd
        .map(|fd| Box::new(move || niruauvi_core::service::signal_ready(fd)) as Box<dyn FnOnce()>);
    match niruauvi_core::service::serve(niruauvi_core::service::Options {
        device: String::new(),
        ready,
        verbose,
    }) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            if verbose {
                eprintln!("niruauvi: the service already runs");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("niruauvi: service: {e}");
            ExitCode::FAILURE
        }
    }
}

fn levels(json: bool) -> ExitCode {
    let hello = niruauvi_core::Hello {
        bands: 0,
        fps: 10,
        stereo: true,
        ..Default::default()
    };
    let mut c = match niruauvi_core::Client::connect(&hello) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("niruauvi: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut last = Instant::now() - std::time::Duration::from_secs(2);
    loop {
        match c.wait(std::time::Duration::from_secs(3600)) {
            Ok(Some(f)) => {
                if last.elapsed().as_millis() < 900 && !f.silent {
                    continue;
                }
                last = Instant::now();
                let db = |v: f32| 20.0 * v.max(1e-5).log10();
                let (l, r) = (f.rms[0], f.rms.get(1).copied().unwrap_or(f.rms[0]));
                let (pl, pr) = (f.peak[0], f.peak.get(1).copied().unwrap_or(f.peak[0]));
                if json {
                    println!(
                        "{{\"silent\":{},\"rms_db\":[{:.1},{:.1}],\"peak_db\":[{:.1},{:.1}]}}",
                        f.silent,
                        db(l),
                        db(r),
                        db(pl),
                        db(pr)
                    );
                } else if f.silent {
                    println!("silent");
                } else {
                    println!(
                        "L {:6.1} dB (peak {:6.1})   R {:6.1} dB (peak {:6.1})",
                        db(l),
                        db(pl),
                        db(r),
                        db(pr)
                    );
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("niruauvi: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
}
