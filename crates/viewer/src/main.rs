//! Corpeti PDF: the window around the reader.
//!
//! corpeti-pdf [FILE]
//! corpeti-pdf --snapshot OUT.ppm WIDTHxHEIGHT@SCALE [FILE] [ACTION...]
//! corpeti-pdf --session WIDTHxHEIGHT@SCALE FILE

// No console beside the window.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod annot_ui;
mod app;
mod djvu;
mod djvu_save;
mod djvu_ui;
mod editor;
mod fetch;
mod fling;
mod ipc;
mod markdown;
mod math;
mod math_syms;
mod md_highlight;
mod md_media;
mod md_pdf;
mod paint;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
mod pinch;
mod platform;
mod pool;
mod recent;
mod session;
mod tools_ui;
mod view;

#[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "android"))))]
mod pinch {
    /// Only Wayland tells about these; elsewhere none is ever made.
    #[allow(dead_code)]
    #[derive(Clone, Copy, Debug)]
    pub enum Pinch {
        Begin,
        Move { zoom: f64, dx: f64, dy: f64 },
        End,
        Hold,
    }
}

use app::{App, Ask, Event};
use std::num::NonZeroU32;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, OwnedDisplayHandle};
use winit::window::{Fullscreen, Window, WindowId};

struct Shell {
    app: App,
    start: Instant,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<OwnedDisplayHandle, Rc<Window>>>,
    display: OwnedDisplayHandle,
    title: String,
    cursor: winit::window::CursorIcon,
    trace: bool,
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    clipboard: Option<smithay_clipboard::Clipboard>,
    /// Scroll by itself and report the time frames take.
    exercise: Option<Exercise>,
}

#[derive(Default)]
struct Exercise {
    frames: Vec<(Duration, Duration)>,
    last: Option<Instant>,
}

impl Shell {
    fn draw(&mut self) {
        let (Some(window), Some(surface)) = (&self.window, &mut self.surface) else { return };
        let size = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return };
        if surface.resize(w, h).is_err() {
            return;
        }
        let Ok(mut buf) = surface.buffer_mut() else { return };
        let t = Instant::now();
        let moving = self.app.draw(&mut buf);
        let spent = t.elapsed();
        window.pre_present_notify();
        let _ = buf.present();
        if self.trace {
            eprintln!("[frame] at {:.1} ms, {:.2} ms, place {:.4}, {}", self.start.elapsed().as_secs_f64() * 1e3, spent.as_secs_f64() * 1e3, self.app.place(), if self.app.settled() { "complete" } else { "waiting for pages" });
        }
        if let Some(e) = &mut self.exercise {
            if let Some(l) = e.last.replace(t) {
                e.frames.push((t - l, spent));
            }
        }
        if moving || self.exercise.is_some() {
            window.request_redraw();
        }
        if self.app.settled() {
            self.open_clipboard();
        }
    }

    /// After anything happened: do what the reader asked for.
    fn after(&mut self, el: &ActiveEventLoop) {
        let Some(window) = self.window.clone() else { return };
        for a in std::mem::take(&mut self.app.asks) {
            match a {
                Ask::Quit => return self.quit(),
                Ask::Minimize => window.set_minimized(true),
                Ask::Maximize => window.set_maximized(!window.is_maximized()),
                Ask::Fullscreen => {
                    self.app.fullscreen = !self.app.fullscreen;
                    window.set_fullscreen(self.app.fullscreen.then_some(Fullscreen::Borderless(None)));
                    self.measure();
                }
                Ask::Move => drop(window.drag_window()),
                Ask::Resize(d) => drop(window.drag_resize_window(d)),
                Ask::Paste => {
                    if let Some(text) = self.paste() {
                        self.app.event(Event::Pasted(text));
                    }
                }
            }
        }
        if let Some((text, primary)) = self.app.copied.take() {
            self.keep(text, primary);
        }
        let title = self.app.title();
        if title != self.title {
            window.set_title(&title);
            self.title = title;
        }
        let cursor = self.app.cursor();
        if cursor != self.cursor {
            window.set_cursor(cursor);
            self.cursor = cursor;
        }
        if self.app.dirty {
            window.request_redraw();
        }
        el.set_control_flow(self.app.wake_at.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    /// Connect to the clipboard. It takes only what comes with the mark of a
    /// key or click that the connection has seen: it has to be there before.
    fn open_clipboard(&mut self) {
        use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
        if self.clipboard.is_none() {
            if let Ok(RawDisplayHandle::Wayland(h)) = self.display.display_handle().map(|h| h.as_raw()) {
                // SAFETY: the display lives until the program ends.
                self.clipboard = Some(unsafe { smithay_clipboard::Clipboard::new(h.display.as_ptr().cast()) });
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    fn keep(&mut self, text: String, primary: bool) {
        self.open_clipboard();
        if let Some(c) = &self.clipboard {
            if primary { c.store_primary(text) } else { c.store(text) }
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    fn paste(&mut self) -> Option<String> {
        self.open_clipboard();
        if let Some(c) = &self.clipboard {
            if let Ok(s) = c.load() {
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
        // Fallback for X11 or headless Wayland sessions.
        for (bin, args) in [("wl-paste", &["--no-newline"][..]), ("xclip", &["-o", "-selection", "clipboard"][..])] {
            if let Ok(o) = std::process::Command::new(bin).args(args).stderr(std::process::Stdio::null()).output() {
                if o.status.success() && !o.stdout.is_empty() {
                    return Some(String::from_utf8_lossy(&o.stdout).into_owned());
                }
            }
        }
        None
    }

    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "android"))))]
    fn keep(&mut self, _text: String, _primary: bool) {
        // Text that is only selected stays out of the one clipboard there is.
        #[cfg(windows)]
        if !_primary {
            platform::copy(_text);
        }
    }

    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "android"))))]
    fn paste(&mut self) -> Option<String> {
        #[cfg(windows)]
        return platform::paste();
        #[cfg(not(windows))]
        None
    }

    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "android"))))]
    fn open_clipboard(&mut self) {}

    fn measure(&mut self) {
        let Some(window) = &self.window else { return };
        self.app.maximized = window.is_maximized();
        self.app.fullscreen = window.fullscreen().is_some();
        let s = window.inner_size();
        let k = window.scale_factor();
        self.app.resize(s.width as usize, s.height as usize, k);
        if !self.app.fullscreen {
            let old = self.app.recent.window;
            let size = if self.app.maximized { old.map_or((1080.0, 860.0), |o| (o.0, o.1)) } else { (s.width as f64 / k, s.height as f64 / k) };
            self.app.recent.window = Some((size.0, size.1, self.app.maximized));
        }
    }

    fn quit(&mut self) {
        self.app.remember();
        self.app.recent.save();
        // Nothing to tidy up: no reason to wait for pages being drawn.
        std::process::exit(0);
    }
}

impl ApplicationHandler<Event> for Shell {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let (w, h, max) = self.app.recent.window.unwrap_or((1080.0, 860.0, false));
        let mut a = Window::default_attributes()
            .with_title(self.app.title())
            .with_decorations(false)
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(320.0, 240.0))
            .with_maximized(max);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
        {
            a = winit::platform::wayland::WindowAttributesExtWayland::with_name(a, "corpeti-pdf", "corpeti-pdf");
            a = winit::platform::x11::WindowAttributesExtX11::with_name(a, "corpeti-pdf", "corpeti-pdf");
        }
        #[cfg(windows)]
        {
            use winit::platform::windows::{CornerPreference, IconExtWindows, WindowAttributesExtWindows};
            // The icon that build.rs puts into the program.
            let icon = |px: u32| winit::window::Icon::from_resource(1, Some(winit::dpi::PhysicalSize::new(px, px))).ok();
            a = a.with_window_icon(icon(32)).with_taskbar_icon(icon(256)).with_undecorated_shadow(true).with_corner_preference(CornerPreference::Round);
        }
        let window = match el.create_window(a) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("corpeti-pdf: can't open a window: {e}");
                std::process::exit(1);
            }
        };
        let surface = softbuffer::Context::new(self.display.clone()).and_then(|c| softbuffer::Surface::new(&c, window.clone()));
        match surface {
            Ok(s) => self.surface = Some(s),
            Err(e) => {
                eprintln!("corpeti-pdf: can't draw on the window: {e}");
                std::process::exit(1);
            }
        }
        self.window = Some(window.clone());
        self.measure();
        window.request_redraw();
    }

    fn user_event(&mut self, el: &ActiveEventLoop, e: Event) {
        let opened = matches!(e, Event::Opened { .. } | Event::OpenedMd { .. });
        self.app.event(e);
        if opened {
            self.app.recent.save();
        }
        self.after(el);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, e: WindowEvent) {
        match e {
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::CloseRequested => self.quit(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.measure(),
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.app.set_modifiers(s.control_key(), s.alt_key(), s.shift_key());
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.app.point(Some((position.x, position.y)));
                self.app.check_external_drag();
            }
            WindowEvent::CursorEntered { .. } | WindowEvent::Focused(true) => {
                self.app.check_external_drag();
            }
            WindowEvent::CursorLeft { .. } => self.app.point(None),
            WindowEvent::MouseInput { state, button: b @ (MouseButton::Left | MouseButton::Middle), .. } => self.app.press(state == ElementState::Pressed, b == MouseButton::Middle),
            WindowEvent::MouseInput { state: ElementState::Pressed, .. } => self.app.halt(),
            WindowEvent::MouseWheel { delta, phase, .. } => match delta {
                MouseScrollDelta::LineDelta(x, y) => self.app.wheel(x as f64, y as f64, false, false),
                MouseScrollDelta::PixelDelta(p) => self.app.wheel(p.x, p.y, true, phase == TouchPhase::Ended),
            },
            WindowEvent::PinchGesture { delta, .. } => self.app.event(Event::Pinch(pinch::Pinch::Move { zoom: 1.0 + delta, dx: 0.0, dy: 0.0 })),
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } if event.state == ElementState::Pressed => self.app.key(&event.logical_key, event.text.as_deref()),
            WindowEvent::HoveredFile(p) => self.app.hover_file(Some(p)),
            WindowEvent::HoveredFileCancelled => self.app.hover_file(None),
            WindowEvent::DroppedFile(p) => self.app.drop_file(p),
            _ => return,
        }
        self.after(el);
    }

    fn new_events(&mut self, _: &ActiveEventLoop, cause: winit::event::StartCause) {
        if let (winit::event::StartCause::ResumeTimeReached { .. }, Some(w)) = (cause, &self.window) {
            w.request_redraw();
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let Some(x) = &self.exercise {
            let n = x.frames.len();
            if n >= 600 {
                let ms = |d: Duration| d.as_secs_f64() * 1e3;
                let mut gaps: Vec<f64> = x.frames[60..].iter().map(|f| ms(f.0)).collect();
                let mut work: Vec<f64> = x.frames[60..].iter().map(|f| ms(f.1)).collect();
                gaps.sort_by(f64::total_cmp);
                work.sort_by(f64::total_cmp);
                let at = |v: &[f64], p: f64| v[((v.len() - 1) as f64 * p) as usize];
                println!("between frames: median {:.2} ms, 99% {:.2}, worst {:.2}; drawing: median {:.2} ms, 99% {:.2}, worst {:.2}", at(&gaps, 0.5), at(&gaps, 0.99), at(&gaps, 1.0), at(&work, 0.5), at(&work, 0.99), at(&work, 1.0));
                std::process::exit(0);
            }
            if x.last.is_some() {
                self.app.wheel(0.0, if n / 150 % 2 == 0 { -40.0 } else { 40.0 }, true, false);
            }
        }
        // The last frame may have left something to wait for.
        if let Some(t) = self.app.wake_at {
            el.set_control_flow(ControlFlow::WaitUntil(t));
        } else {
            el.set_control_flow(ControlFlow::Wait);
        }
    }
}

#[global_allocator]
static ALLOC: corpeti_core::alloc::Large = corpeti_core::alloc::Large;

fn main() {
    corpeti_core::alloc::start();
    #[cfg(windows)]
    platform::attach_console();
    let start = Instant::now();
    let mut args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    match args.first().map(|s| s.as_str()) {
        Some("--help" | "-h") => {
            println!("usage: corpeti-pdf [FILE or http(s) ADDRESS]\n\nSupports PDF and DjVu (layers, page organizer, merge/split) and Markdown (reading & editing).\nKeys: arrows, Space, Page Up/Down, Home, End; Ctrl +/-/0/1/2 zoom; digits or Ctrl+G go to page;\nCtrl+F find, Enter/Shift+Enter next and previous; Ctrl+C copy, Ctrl+V paste, Ctrl+A select all;\nPages sidebar (F9): drag to reorder or drag to another window, R/Shift+R rotate, Ctrl+D duplicate,\nDel delete, Ctrl+C/V copy-paste pages across windows, Ctrl+Z/Y undo/redo, Ctrl+S save;\nMarkdown: Ctrl+N new, Ctrl+E read/edit, Ctrl+\\ split preview, Ctrl+S save, Ctrl+B/I/K format;\nF9 pages/contents/layers, F11 full screen, Alt+Left back, Ctrl+O open, Ctrl+Q quit");
            return;
        }
        Some("--version") => return println!("corpeti-pdf {}", env!("CARGO_PKG_VERSION")),
        Some("--snapshot") => return snapshot(&args[1..]),
        Some("--session") => return session::run(&args[1..]),
        _ => {}
    }
    let exercise = args.first().is_some_and(|a| a == "--exercise").then(|| {
        args.remove(0);
        Exercise::default()
    });
    let el = match EventLoop::<Event>::with_user_event().build() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("corpeti-pdf: no display to open a window on: {e}");
            std::process::exit(1);
        }
    };
    let proxy = parking_lot::Mutex::new(el.create_proxy());
    let tell: app::Tell = Arc::new(move |e| drop(proxy.lock().send_event(e)));
    let mut app = App::new(tell.clone());
    if exercise.is_none() {
        app.recent = recent::Recent::load();
    }
    // The document opens while the window does.
    if let Some(f) = args.first() {
        let f = platform::local_path(f);
        if fetch::is_url(f) {
            app.open_url(f);
        } else {
            app.open(Path::new(f), "");
        }
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    pinch::listen(&el.owned_display_handle(), Box::new(move |p| tell(Event::Pinch(p))));
    let display = el.owned_display_handle();
    let mut shell = Shell { app, start, window: None, surface: None, display, title: String::new(), cursor: Default::default(), trace: std::env::var_os("CORPETI_TRACE").is_some(), #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))] clipboard: None, exercise };
    if let Err(e) = el.run_app(&mut shell) {
        eprintln!("corpeti-pdf: {e}");
    }
}

/// Draw the window into a file, after doing some things in it.
fn snapshot(args: &[String]) {
    let size = args.get(1).and_then(|s| {
        let (w, r) = s.split_once('x')?;
        let (h, k) = r.split_once('@').unwrap_or((r, "1"));
        Some((w.parse::<usize>().ok()?, h.parse::<usize>().ok()?, k.parse::<f64>().ok()?))
    });
    let Some((w, h, k)) = size else { return eprintln!("usage: --snapshot OUT.ppm WIDTHxHEIGHT@SCALE [FILE] [ACTION...]") };
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = parking_lot::Mutex::new(tx);
    let mut app = App::new(Arc::new(move |e| drop(tx.lock().send(e))));
    app.eager = true;
    app.resize(w, h, k);
    let mut px = vec![0u32; w * h];
    let settle = |app: &mut App, px: &mut Vec<u32>| {
        let start = Instant::now();
        loop {
            let moving = app.draw(px);
            while let Ok(e) = rx.recv_timeout(Duration::from_millis(if moving { 1 } else { 30 })) {
                app.event(e);
            }
            if !app.dirty && !moving && app.settled() || start.elapsed() > Duration::from_secs(20) {
                break;
            }
        }
        app.draw(px);
    };
    if let Some(f) = args.get(2).filter(|f| fetch::is_url(f)) {
        app.open_url(f);
    } else if let Some(f) = args.get(2).filter(|f| !f.is_empty()) {
        app.open(Path::new(f), "");
    }
    settle(&mut app, &mut px);
    let mut longest = Duration::ZERO;
    for a in args.iter().skip(3) {
        let (what, v) = a.split_once('=').unwrap_or((a, ""));
        let pair = || v.split_once(',').and_then(|(x, y)| Some((x.parse::<f64>().ok()? * k, y.parse::<f64>().ok()? * k)));
        use winit::keyboard::{Key, NamedKey};
        match what {
            "point" => app.point(pair()),
            "click" => {
                app.point(pair());
                app.press(true, false);
                app.press(false, false);
            }
            "hold" => app.press(true, false),
            "scroll" => app.wheel(0.0, -v.parse::<f64>().unwrap_or(0.0) * k / app.reach(), true, false),
            "ctrl" => {
                app.set_modifiers(v == "1", app.alt, app.shift);
                continue;
            }
            "shift" => {
                app.set_modifiers(app.ctrl, app.alt, v == "1");
                continue;
            }
            "type" => v.chars().for_each(|c| app.key(&Key::Character(c.to_string().into()), Some(&c.to_string()))),
            "enter" => app.key(&Key::Named(NamedKey::Enter), None),
            "drag" => {
                app.press(true, false);
                app.point(pair());
                app.press(false, false);
            }
            "copy" => {
                app.ctrl = true;
                app.key(&Key::Character("c".into()), None);
                app.ctrl = false;
                settle(&mut app, &mut px);
                println!("{:?}", app.copied.take().map(|c| c.0));
            }
            "find" => {
                app.ctrl = true;
                app.key(&Key::Character("f".into()), None);
                app.ctrl = false;
                v.chars().for_each(|c| app.key(&Key::Character(c.to_string().into()), Some(&c.to_string())));
            }
            "f9" => app.key(&Key::Named(NamedKey::F9), None),
            "md_edit" => {
                app.ctrl = true;
                app.key(&Key::Character("e".into()), None);
                app.ctrl = false;
            }
            "md_split" => {
                app.ctrl = true;
                app.key(&Key::Character("\\".into()), None);
                app.ctrl = false;
            }
            "md_new" => {
                app.ctrl = true;
                app.key(&Key::Character("n".into()), None);
                app.ctrl = false;
            }
            "tools" => app.open_tools_tab(v),
            "redact" => app.enter_redact_mode(),
            "apply_redactions" => app.apply_redactions_in_memory(),
            "save_menu" => app.open_save_menu(),
            "diff" => app.open_diff_path(Path::new(v)),
            "diff_mode" => app.set_diff_mode(v),
            "end" => app.key(&Key::Named(NamedKey::End), None),
            "save" => app.write_book_to(v.into()),
            "insert" => app.event(Event::InsertChosen(vec![v.into()])),
            "wait" => std::thread::sleep(Duration::from_millis(v.parse().unwrap_or(0))),
            "go" => {
                // So long, no matter what is missing.
                let until = Instant::now() + Duration::from_millis(v.parse().unwrap_or(0));
                while Instant::now() < until {
                    let t = Instant::now();
                    app.draw(&mut px);
                    longest = longest.max(t.elapsed());
                    while let Ok(e) = rx.recv_timeout(Duration::from_millis(16)) {
                        app.event(e);
                    }
                }
                continue;
            }
            "roll" => {
                app.wheel(0.0, -v.parse::<f64>().unwrap_or(0.0) * k / app.reach(), true, false);
                continue;
            }
            "press" => {
                v.chars().for_each(|c| app.key(&Key::Character(c.to_string().into()), Some(&c.to_string())));
                continue;
            }
            "now" => {
                app.draw(&mut px);
                continue;
            }
            _ => eprintln!("unknown action {a}"),
        }
        settle(&mut app, &mut px);
    }
    if !longest.is_zero() {
        println!("longest frame {:.1} ms", longest.as_secs_f64() * 1e3);
    }
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    out.extend(px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]));
    if let Err(e) = std::fs::write(&args[0], out) {
        eprintln!("{}: {e}", args[0]);
    }
}
