//! A reading session without a window, timed: `--session SIZE FILE`.
//!
//! It opens a file, scrolls, jumps, zooms and pans with the same input a
//! reader gives, at 60 frames a second, and prints as JSON how long frames
//! took, how much of the pages was missing or blurry meanwhile, how long it
//! took until all was sharp, and the memory. `bench/session.py` runs it.
//! Not in it: handing the finished frame to the screen.

use crate::app::{App, Event};
use crate::pinch::Pinch;
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::keyboard::{Key, NamedKey};

const TICK: Duration = Duration::from_nanos(16_666_667);
/// Longest wait for a page.
const LIMIT: Duration = Duration::from_secs(20);
/// After this long without work, the reader has given memory back.
const REST: Duration = Duration::from_millis(2500);

struct Session {
    app: App,
    rx: Receiver<Event>,
    px: Vec<u32>,
    /// Time spent on events since the last frame: it delays the next one.
    events: Duration,
    /// Milliseconds of work for each frame.
    frames: Vec<f64>,
    /// Parts of the pages that were missing and blurry in each frame.
    none: Vec<f64>,
    blurry: Vec<f64>,
    /// Most memory seen, in MB.
    peak: f64,
    out: Vec<String>,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// Memory of its own, and of files it has mapped, in MB. The system takes the
/// latter back whenever it needs it.
fn memory() -> (f64, f64) {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let get = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)?.trim().strip_suffix(" kB")?.trim().parse::<f64>().ok()).unwrap_or(0.0) / 1024.0;
    (get("RssAnon:"), get("RssFile:"))
}

/// The value that a part `p` of all are not above.
fn at(v: &[f64], p: f64) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v.get(((v.len() as f64 * p).ceil() as usize).clamp(1, v.len().max(1)) - 1).copied().unwrap_or(0.0)
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

fn times(v: &[f64]) -> String {
    format!("{{\"n\":{},\"median\":{:.2},\"p95\":{:.2},\"worst\":{:.2}}}", v.len(), at(v, 0.5), at(v, 0.95), at(v, 1.0))
}

impl Session {
    fn event(&mut self, e: Event) {
        let t = Instant::now();
        self.app.event(e);
        self.events += t.elapsed();
    }

    fn draw(&mut self) -> bool {
        let t = Instant::now();
        let moving = self.app.draw(&mut self.px);
        self.frames.push(ms(t.elapsed() + std::mem::take(&mut self.events)));
        let (none, blurry) = self.app.lacking();
        if std::env::var_os("CORPETI_TRACE").is_some() {
            eprintln!("[frame] {:.1} ms, place {:.3}, blank {none:.2}, blurry {blurry:.2}", self.frames[self.frames.len() - 1], self.app.place());
        }
        self.none.push(none);
        self.blurry.push(blurry);
        self.peak = self.peak.max(memory().0);
        moving
    }

    /// Something moves: `step` acts before each frame, until it returns false.
    fn animate(&mut self, mut step: impl FnMut(&mut App, usize) -> bool) {
        let mut next = Instant::now();
        for i in 0.. {
            let t = Instant::now();
            let on = step(&mut self.app, i);
            self.events += t.elapsed();
            if !on {
                break;
            }
            self.draw();
            // A frame that comes late makes the ones after it late, too.
            next = (next + TICK).max(Instant::now());
            while let Some(left) = next.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
                if let Ok(e) = self.rx.recv_timeout(left) {
                    self.event(e);
                }
            }
        }
    }

    /// Draw whenever there is something new, for so long or until all is
    /// sharp. When there was a picture of everything, and when a sharp one.
    fn wait(&mut self, since: Instant, rest: Option<Duration>) -> (f64, f64) {
        let mut first = None;
        loop {
            let moving = self.draw();
            let now = ms(since.elapsed());
            let (none, blurry) = (self.none[self.none.len() - 1], self.blurry[self.blurry.len() - 1]);
            if none == 0.0 {
                first.get_or_insert(now);
            }
            if rest.map_or(none + blurry == 0.0, |r| since.elapsed() > r) || since.elapsed() > LIMIT {
                return (first.unwrap_or(now), now);
            }
            if moving {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            // As the window does: sleep until something happens.
            let end = since + rest.unwrap_or(LIMIT);
            let until = self.app.wake_at.map_or(end, |w| w.min(end));
            if let Ok(e) = self.rx.recv_timeout(until.saturating_duration_since(Instant::now()) + Duration::from_micros(100)) {
                self.event(e);
                while let Ok(e) = self.rx.try_recv() {
                    self.event(e);
                }
            }
        }
    }

    fn begin(&mut self) {
        self.frames.clear();
        self.none.clear();
        self.blurry.clear();
    }

    /// Report the frames since `begin`, and what else there is to say.
    fn end(&mut self, name: &str, more: &[(&str, String)]) {
        let late = self.frames.iter().filter(|&&f| f > ms(TICK)).count();
        let mut s = format!("\"{name}\":{{\"frame_ms\":{},\"late\":{late},\"blank\":{:.4},\"blurry\":{:.4}", times(&self.frames), mean(&self.none), mean(&self.blurry));
        for (k, v) in more {
            s += &format!(",\"{k}\":{v}");
        }
        self.out.push(s + "}");
    }

    /// Memory once the reader has had time to give some back.
    fn rest(&mut self) -> f64 {
        self.wait(Instant::now(), Some(REST));
        memory().0
    }

    fn go(&mut self, page: usize) {
        for c in (page + 1).to_string().chars() {
            self.app.key(&Key::Character(c.to_string().into()), Some(&c.to_string()));
        }
        self.app.key(&Key::Named(NamedKey::Enter), None);
    }

    /// One step of the wheel with Ctrl held.
    fn zoom(&mut self, by: f64) {
        self.app.set_modifiers(true, false, false);
        self.app.wheel(0.0, by.ln() / 0.14, false, false);
        self.app.set_modifiers(false, false, false);
    }

    fn pan(&mut self, frames: usize, dx: f64, dy: f64) {
        self.animate(|app, i| {
            app.wheel(-dx / app.reach(), -dy / app.reach(), true, false);
            i < frames
        });
        self.app.halt();
    }

    fn scroll(&mut self, pages: f64, h: f64) -> f64 {
        let from = self.app.place();
        let mut was = f64::MIN;
        self.animate(|app, i| {
            // Five screens a second, for half a minute at most.
            app.wheel(0.0, -h / 12.0 / app.reach(), true, false);
            let at = app.place();
            i < 1800 && at - from < pages && std::mem::replace(&mut was, at) != at
        });
        self.app.halt();
        self.app.place() - from
    }
}

pub fn run(args: &[String]) {
    let size = args.first().and_then(|s| {
        let (w, r) = s.split_once('x')?;
        let (h, k) = r.split_once('@').unwrap_or((r, "1"));
        Some((w.parse::<usize>().ok()?, h.parse::<usize>().ok()?, k.parse::<f64>().ok()?))
    });
    let (Some((w, h, k)), Some(file)) = (size, args.get(1)) else { return eprintln!("usage: --session WIDTHxHEIGHT@SCALE FILE") };
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = parking_lot::Mutex::new(tx);
    let mut app = App::new(Arc::new(move |e| drop(tx.lock().send(e))));
    app.resize(w, h, k);
    let mut s = Session { app, rx, px: vec![0; w * h], events: Duration::ZERO, frames: Vec::new(), none: Vec::new(), blurry: Vec::new(), peak: 0.0, out: Vec::new() };
    let tall = h as f64;

    let t = Instant::now();
    s.app.open(Path::new(file), "");
    let (first, sharp) = s.wait(t, None);
    let pages = s.app.page_count();
    if pages == 0 {
        eprintln!("{file}: can't be opened");
        std::process::exit(1);
    }
    s.end("open", &[("first_ms", format!("{first:.1}")), ("sharp_ms", format!("{sharp:.1}"))]);
    let mut memories = vec![s.rest()];

    let mut seed = 1u64;
    for round in 1..=2 {
        let name = |n: &str| if round == 1 { n.to_string() } else { format!("{n}_again") };
        if pages > 1 {
            s.begin();
            let far = s.scroll(50.0, tall);
            let t = Instant::now();
            let (_, sharp) = s.wait(t, None);
            s.end(&name("scroll"), &[("pages", format!("{far:.1}")), ("sharp_ms", format!("{sharp:.1}"))]);

            // Anywhere in the document, waiting for each.
            let mut any = || {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) as usize % pages
            };
            let to: Vec<usize> = (0..40).map(|_| any()).collect();
            s.begin();
            let (mut firsts, mut sharps) = (Vec::new(), Vec::new());
            for &p in &to[..20] {
                let t = Instant::now();
                s.go(p);
                let (f, a) = s.wait(t, None);
                firsts.push(f);
                sharps.push(a);
            }
            s.end(&name("jump"), &[("first_ms", times(&firsts)), ("sharp_ms", times(&sharps))]);

            // One after the other without waiting: what was begun for the
            // others must not be in the way of the last.
            s.begin();
            for &p in &to[20..] {
                s.go(p);
                s.animate(|_, i| i < 2);
            }
            let t = Instant::now();
            s.go(to[0]);
            let (first, sharp) = s.wait(t, None);
            s.end(&name("hurry"), &[("first_ms", format!("{first:.1}")), ("sharp_ms", format!("{sharp:.1}"))]);
            s.go(0);
            s.wait(Instant::now(), None);
        }

        // To about nine times the size and back, step by step.
        let start = s.app.percent();
        for (n, by) in [("zoom_in", 1.25), ("zoom_out", 0.8)] {
            s.begin();
            let mut sharps = Vec::new();
            for _ in 0..10 {
                let t = Instant::now();
                s.zoom(by);
                sharps.push(s.wait(t, None).1);
            }
            s.end(&name(n), &[("sharp_ms", times(&sharps)), ("percent", format!("[{start:.0},{:.0}]", s.app.percent()))]);
        }

        // With two fingers, without a stop.
        s.begin();
        for by in [4.0f64, 0.25] {
            let step = by.powf(1.0 / 45.0);
            s.animate(|app, i| {
                if i < 45 {
                    app.event(Event::Pinch(Pinch::Move { zoom: step, dx: 0.0, dy: 0.0 }));
                }
                i < 45
            });
        }
        let t = Instant::now();
        let (_, sharp) = s.wait(t, None);
        s.end(&name("pinch"), &[("sharp_ms", format!("{sharp:.1}"))]);

        // Around on a page four times as large: there, and the same way back.
        for _ in 0..2 {
            s.zoom(2.0);
        }
        s.wait(Instant::now(), None);
        s.begin();
        let step = tall / 40.0;
        for (x, y) in [(step, step), (-step, step), (step, -step), (-step, -step)] {
            s.pan(45, x, y);
        }
        let t = Instant::now();
        let (_, sharp) = s.wait(t, None);
        s.end(&name("pan"), &[("sharp_ms", format!("{sharp:.1}"))]);
        for _ in 0..2 {
            s.zoom(0.5);
        }
        s.wait(Instant::now(), None);
        memories.push(s.rest());
    }
    let rest: Vec<String> = memories.iter().map(|m| format!("{m:.1}")).collect();
    println!("{{\"pages\":{pages},{},\"memory\":{{\"rest_mb\":[{}],\"peak_mb\":{:.1},\"mapped_mb\":{:.1}}}}}", s.out.join(","), rest.join(","), s.peak, memory().1);
}
