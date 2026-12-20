//! Pages go on by themselves after the fingers leave the touchpad, and slow
//! down. Everything here is a function of time: frames only ask how far it
//! has come since the last one.
//!
//! The rules and numbers are those of GTK 3.24, which Evince uses:
//! gtkscrolledwindow.c (scroll_history_push, scroll_history_finish,
//! gtk_scrolled_window_accumulate_velocity) and gtkkineticscrolling.c.

use std::time::{Duration, Instant};

/// Each second the speed falls by e this many times, so in all it goes as far
/// as it would at full speed in a quarter of a second (DECELERATION_FRICTION).
const FRICTION: f64 = 4.0;
/// Movement this old says nothing of the speed (SCROLL_CAPTURE_THRESHOLD_MS).
const MEMORY: Duration = Duration::from_millis(150);
/// A flick at least this fast, for the speed left of the one before, adds to
/// it (VELOCITY_ACCUMULATION_FLOOR, _CEIL and _MAX).
const FLOOR: f64 = 0.33;
const CEIL: f64 = 1.0;
const MOST: f64 = 6.0;
/// With less than this to go, in pixels, it is there. GTK waits until it is
/// slower than 0.1 pixels per second: seconds of frames that show nothing.
const REST: f64 = 0.5;

/// How far fingers move what is this large, for each pixel they are said to
/// have moved: more in larger views (get_scroll_unit, and the tenth that
/// gdkdevice-wayland.c makes of a pixel). Small ones are not slowed down.
pub fn reach(size: f64) -> f64 {
    (size.powf(2.0 / 3.0).min(size / 2.0) / 10.0).max(1.0)
}

#[derive(Default)]
pub struct Fling {
    /// What the fingers did last, right and down.
    moves: Vec<(Instant, [f64; 2])>,
    last: Option<Flick>,
}

struct Flick {
    since: Instant,
    /// Pixels per second at first.
    speed: [f64; 2],
    /// How far it has come in the frames so far.
    done: [f64; 2],
    /// Stopped by fingers. The next flick still adds to what its speed would
    /// be by then.
    held: bool,
}

impl Fling {
    /// The fingers moved the page this far.
    pub fn drag(&mut self, now: Instant, by: [f64; 2]) {
        self.hold();
        self.moves.retain(|m| now.saturating_duration_since(m.0) <= MEMORY);
        self.moves.push((now, by));
    }

    /// Fingers are on the touchpad.
    pub fn hold(&mut self) {
        if let Some(l) = &mut self.last {
            l.held = true;
        }
    }

    /// The fingers left. If they had rested before, it stays where it is.
    pub fn lift(&mut self, now: Instant) {
        self.moves.retain(|m| now.saturating_duration_since(m.0) <= MEMORY);
        let moves = std::mem::take(&mut self.moves);
        let before = self.last.take();
        let Some(first) = moves.first() else { return };
        // Events that were kept waiting may come all at once.
        let secs = now.saturating_duration_since(first.0).as_secs_f64().max(0.01);
        let speed = [0, 1].map(|i| {
            let v = moves.iter().map(|m| m.1[i]).sum::<f64>() / secs;
            let left = before.as_ref().map_or(0.0, |b| b.speed[i] * b.slowed(now));
            if left * v > 0.0 && v.abs() >= left.abs() * FLOOR {
                v + left * ((v / left - FLOOR) / (CEIL - FLOOR)).min(MOST)
            } else {
                v
            }
        });
        self.last = Some(Flick { since: now, speed, done: [0.0; 2], held: false });
    }

    /// How far to move since the last time, right and down; None if it is
    /// not moving.
    pub fn step(&mut self, now: Instant) -> Option<[f64; 2]> {
        let left = self.left();
        let l = self.last.as_mut().filter(|l| !l.held)?;
        let at = l.speed.map(|v| v / FRICTION * (1.0 - l.slowed(now)));
        let end = l.speed.map(|v| v / FRICTION);
        if (0..2).all(|i| (end[i] - at[i]).abs() < REST) {
            self.last = None;
            return Some(left);
        }
        let by = [at[0] - l.done[0], at[1] - l.done[1]];
        l.done = at;
        Some(by)
    }

    /// There is nothing more to see to the sides, or up or down.
    pub fn block(&mut self, hit: [bool; 2]) {
        if let Some(l) = &mut self.last {
            for i in (0..2).filter(|&i| hit[i]) {
                (l.speed[i], l.done[i]) = (0.0, 0.0);
            }
            if l.speed == [0.0; 2] {
                self.last = None;
            }
        }
    }

    pub fn moving(&self) -> bool {
        self.last.as_ref().is_some_and(|l| !l.held)
    }

    /// How far it still goes.
    pub fn left(&self) -> [f64; 2] {
        self.last.as_ref().filter(|l| !l.held).map_or([0.0; 2], |l| [0, 1].map(|i| l.speed[i] / FRICTION - l.done[i]))
    }
}

impl Flick {
    /// Part of the speed that is left.
    fn slowed(&self, now: Instant) -> f64 {
        (-FRICTION * now.saturating_duration_since(self.since).as_secs_f64()).exp()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// Fingers move down at a speed for 200 ms, 8 ms between events, and
    /// leave after a pause on top of that.
    fn swipe(f: &mut Fling, from: Instant, speed: f64, pause: u32) -> Instant {
        for i in 0..25 {
            f.drag(from + MS * 8 * i, [0.0, speed * 0.008]);
        }
        let up = from + MS * (200 + pause);
        f.lift(up);
        up
    }

    /// Goes on until it stops, with a frame every so often: how far and long.
    fn run(f: &mut Fling, from: Instant, frame: Duration) -> (f64, f64) {
        let (mut far, mut now) = (0.0, from);
        while let Some(by) = f.step(now) {
            far += by[1];
            now += frame;
            assert!(now < from + Duration::from_secs(10), "it never stops");
        }
        (far, (now - from).as_secs_f64())
    }

    #[test]
    fn larger_views_move_further() {
        // As measured with a GtkScrolledWindow of this height.
        assert!((reach(860.0) - 9.04).abs() < 0.01);
        assert!(reach(1300.0) > reach(860.0) && reach(10.0) == 1.0 && reach(0.0) == 1.0);
    }

    #[test]
    fn it_goes_a_quarter_of_its_speed_and_stops() {
        let mut f = Fling::default();
        let up = swipe(&mut f, Instant::now(), 2000.0, 0);
        assert!((f.left()[1] - 500.0).abs() < 30.0, "{:?}", f.left());
        let (far, secs) = run(&mut f, up, MS * 8);
        assert!((far - 500.0).abs() < 30.0, "{far}");
        // Half a pixel is left after ln(500 / 0.5) / 4 s.
        assert!((secs - 1.73).abs() < 0.05, "{secs}");
        assert!(!f.moving() && f.left() == [0.0; 2]);
    }

    #[test]
    fn frames_make_no_difference() {
        let from = Instant::now();
        let runs = [1000.0 / 60.0, 1000.0 / 180.0, 333.0, 2000.0].map(|ms| {
            let mut f = Fling::default();
            let up = swipe(&mut f, from, 3000.0, 0);
            run(&mut f, up, Duration::from_secs_f64(ms / 1e3)).0
        });
        assert!(runs.iter().all(|r| (r - runs[0]).abs() < 1e-6), "{runs:?}");
        // Nor on the way.
        let after = |frames: u32| {
            let mut f = Fling::default();
            let up = swipe(&mut f, from, 3000.0, 0);
            (1..=frames).filter_map(|i| f.step(up + MS * 300 * i / frames)).map(|b| b[1]).sum::<f64>()
        };
        assert!((after(1) - after(54)).abs() < 1e-6);
    }

    #[test]
    fn fingers_that_rest_stop_it() {
        let go = |pause| {
            let mut f = Fling::default();
            swipe(&mut f, Instant::now(), 2000.0, pause);
            f.left()[1]
        };
        assert!(go(50) < go(0) && go(100) < go(50));
        assert_eq!(go(160), 0.0);
        let mut f = Fling::default();
        f.lift(Instant::now());
        assert!(!f.moving());
    }

    #[test]
    fn flicks_add_up_within_limits() {
        let mut f = Fling::default();
        let mut up = swipe(&mut f, Instant::now(), 2000.0, 0);
        let one = f.left()[1];
        let mut far = Vec::new();
        for _ in 0..20 {
            f.step(up + MS * 50);
            up = swipe(&mut f, up + MS * 100, 2000.0, 0);
            far.push(f.left()[1]);
        }
        assert!(far[0] > one * 1.5, "{one} {far:?}");
        assert!(far.iter().all(|&l| l < one * 2.6), "{one} {far:?}");
        // Not a slow one, nor one the other way, nor after a click.
        let mut f = Fling::default();
        let up = swipe(&mut f, Instant::now(), 9000.0, 0);
        swipe(&mut f, up, 500.0, 0);
        assert!((f.left()[1] - 125.0).abs() < 10.0, "{:?}", f.left());
        swipe(&mut f, up + MS * 200, -2000.0, 0);
        assert!((f.left()[1] + one).abs() < 1.0, "{:?}", f.left());
        f = Fling::default();
        swipe(&mut f, up, 2000.0, 0);
        assert!((f.left()[1] - one).abs() < 1.0, "{:?}", f.left());
    }

    #[test]
    fn touching_stops_it_and_so_do_the_ends() {
        let from = Instant::now();
        let mut f = Fling::default();
        let up = swipe(&mut f, from, 2000.0, 0);
        assert!(f.step(up + MS * 10).is_some());
        f.hold();
        assert!(!f.moving() && f.step(up + MS * 20).is_none() && f.left() == [0.0; 2]);
        // To the side it goes on after the end of the document.
        let mut f = Fling::default();
        f.drag(from, [10.0, 10.0]);
        f.lift(from + MS * 10);
        f.block([false, true]);
        assert!(f.moving());
        let by = f.step(from + MS * 100).unwrap();
        assert!(by[0] > 0.0 && by[1] == 0.0);
        f.block([true, false]);
        assert!(!f.moving());
    }

    #[test]
    fn events_all_at_once_make_no_wild_speed() {
        let now = Instant::now();
        let mut f = Fling::default();
        (0..3).for_each(|_| f.drag(now, [0.0, 10.0]));
        f.lift(now);
        assert!(f.left()[1] <= 30.0 / 0.01 / FRICTION);
    }
}
