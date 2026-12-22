//! Where the reader is in the document, and what that puts on the screen.
//!
//! The position is a page and an offset into it, never an offset from the
//! start of the document: only the pages in sight are ever measured, so a
//! million pages open as fast as one.

use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Spread {
    #[default]
    Single,
    /// Two pages side-by-side: (1-2), (3-4), ...
    TwoUp,
    /// Book cover spread: page 1 alone, then facing pairs (2-3), (4-5), ...
    BookCover,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fit {
    /// A comfortable reading width.
    Auto,
    Width,
    Page,
    /// The scale stays as it is.
    Free,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spot {
    pub page: usize,
    /// How far down the page, as a part of its height.
    pub y: f64,
}

/// A page on the screen, in pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Placed {
    pub page: usize,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

type Sizer = Box<dyn Fn(usize) -> (f64, f64)>;

pub struct View {
    pub count: usize,
    sizer: Sizer,
    sizes: RefCell<HashMap<usize, (f64, f64)>>,
    /// Pixels per point.
    pub scale: f64,
    pub fit: Fit,
    pub spread: Spread,
    /// Area for pages, in pixels.
    pub w: f64,
    pub h: f64,
    /// Pixels per logical pixel.
    pub dpi: f64,
    page: usize,
    /// Screen top relative to the top of `page`, in pixels.
    y: f64,
    /// Horizontal distance from being centered, in pixels.
    x: f64,
    /// Progress at the last screenful.
    end: f64,
    /// Where pages go if there is room: from -1, left and top, to 1.
    pub align: (i32, i32),
}

const GAP: f64 = 12.0;
const MARGIN: f64 = 16.0;
const READING_WIDTH: f64 = 920.0;

impl View {
    pub fn new(count: usize, sizer: Sizer) -> View {
        View {
            count,
            sizer,
            sizes: Default::default(),
            scale: 1.0,
            fit: Fit::Auto,
            spread: Spread::Single,
            w: 1.0,
            h: 1.0,
            dpi: 1.0,
            page: 0,
            y: f64::MIN,
            x: 0.0,
            end: 1.0,
            align: (0, 0),
        }
    }

    /// First page index of the visual row containing `page`.
    fn row_start(&self, page: usize) -> usize {
        if self.count == 0 {
            return 0;
        }
        let p = page.min(self.count - 1);
        match self.spread {
            Spread::Single => p,
            Spread::TwoUp => p & !1,
            Spread::BookCover => {
                if p == 0 { 0 } else { ((p - 1) & !1) + 1 }
            }
        }
    }

    fn row_pages(&self, start: usize) -> (usize, Option<usize>) {
        let a = self.row_start(start);
        let has_b = match self.spread {
            Spread::Single => false,
            Spread::TwoUp => a + 1 < self.count,
            Spread::BookCover => a > 0 && a + 1 < self.count,
        };
        (a, has_b.then_some(a + 1))
    }

    fn next_row(&self, start: usize) -> Option<usize> {
        let (a, b) = self.row_pages(start);
        let n = b.unwrap_or(a) + 1;
        (n < self.count).then_some(n)
    }

    fn prev_row(&self, start: usize) -> Option<usize> {
        let a = self.row_start(start);
        (a > 0).then(|| self.row_start(a - 1))
    }

    fn row_size(&self, start: usize) -> (f64, f64) {
        let (a, b) = self.row_pages(start);
        let (wa, ha) = self.size(a);
        if let Some(bp) = b {
            let (wb, hb) = self.size(bp);
            (wa + self.gap() + wb, ha.max(hb))
        } else {
            (wa, ha)
        }
    }

    fn row_size_pt(&self, start: usize) -> (f64, f64, bool) {
        let (a, b) = self.row_pages(start);
        let (wa, ha) = self.size_pt(a);
        if let Some(bp) = b {
            let (wb, hb) = self.size_pt(bp);
            (wa + wb, ha.max(hb), true)
        } else {
            (wa, ha, false)
        }
    }

    pub fn set_spread(&mut self, spread: Spread) {
        if self.spread == spread {
            return;
        }
        let spot = self.spot();
        self.spread = spread;
        self.x = 0.0;
        self.page = self.row_start(spot.page);
        self.refit();
        self.go(spot);
    }

    fn size(&self, page: usize) -> (f64, f64) {
        let mut s = self.sizes.borrow_mut();
        if s.len() > 100_000 {
            s.clear();
        }
        let (w, h) = *s.entry(page).or_insert_with(|| (self.sizer)(page));
        ((w * self.scale).round().max(1.0), (h * self.scale).round().max(1.0))
    }

    /// Pages may have other sizes now.
    pub fn measure(&mut self) {
        let spot = self.spot();
        self.sizes.borrow_mut().clear();
        self.refit();
        if self.y != f64::MIN {
            self.go(spot);
        }
        self.settle();
    }

    fn gap(&self) -> f64 {
        (GAP * self.dpi).round()
    }

    fn margin(&self) -> f64 {
        (MARGIN * self.dpi).round()
    }

    pub fn resize(&mut self, w: f64, h: f64, dpi: f64) {
        let spot = self.spot();
        let fresh = self.y == f64::MIN;
        if self.fit == Fit::Free {
            self.scale *= dpi / self.dpi;
        }
        (self.w, self.h, self.dpi) = (w.max(1.0), h.max(1.0), dpi);
        self.refit();
        if !fresh {
            self.go(spot);
        }
        self.settle();
    }

    pub fn set_fit(&mut self, fit: Fit) {
        let spot = self.spot();
        self.fit = fit;
        self.x = 0.0;
        self.refit();
        self.go(spot);
    }

    fn refit(&mut self) {
        let old = std::mem::replace(&mut self.scale, 1.0);
        let (pw, ph, paired) = self.row_size_pt(self.page);
        let gap = if paired { self.gap() } else { 0.0 };
        let room = (self.w - 2.0 * self.margin() - gap).max(50.0);
        let auto_cap = if self.spread == Spread::Single { READING_WIDTH } else { READING_WIDTH * 1.85 };
        self.scale = match self.fit {
            Fit::Auto => room.min(auto_cap * self.dpi) / pw,
            Fit::Width => room / pw,
            Fit::Page => (room / pw).min((self.h - 2.0 * self.margin()).max(50.0) / ph),
            Fit::Free => old,
        };
        self.limit_scale();
    }

    fn size_pt(&self, page: usize) -> (f64, f64) {
        self.size(page);
        let (w, h) = self.sizes.borrow()[&page];
        (w.max(1e-3), h.max(1e-3))
    }

    fn limit_scale(&mut self) {
        // Small enough for a whole page, large enough for its finest detail,
        // with whole pages still in the range of pixel coordinates.
        let (pw, ph) = self.size_pt(self.page);
        let side = pw.max(ph);
        let least = (0.05 * self.dpi).min(100.0 / side);
        self.scale = self.scale.clamp(least, (128.0 * self.dpi).min(5e8 / side).max(least));
    }

    /// Zoom by `k`, keeping what is at (cx, cy) in place.
    pub fn zoom(&mut self, k: f64, cx: f64, cy: f64) {
        let Some((p, u, v)) = self.nearest(cx, cy) else { return };
        self.fit = Fit::Free;
        let rs = self.row_start(p);
        self.page = rs;
        self.scale *= k;
        self.limit_scale();
        let (rw, rh) = self.row_size(rs);
        let (a, b) = self.row_pages(rs);
        let (wa, ha) = self.size(a);
        let (px_in_row, py_in_row, pw, ph) = if b == Some(p) {
            let (wb, hb) = self.size(p);
            (wa + self.gap(), (rh - hb) * 0.5, wb, hb)
        } else {
            (0.0, (rh - ha) * 0.5, wa, ha)
        };
        self.y = py_in_row + v * ph - cy;
        self.x = (px_in_row + u * pw) - cx - (rw - self.w) / 2.0;
        self.settle();
    }

    /// The page nearest to a point, and where in it (from 0 to 1 inside).
    pub fn nearest(&self, x: f64, y: f64) -> Option<(usize, f64, f64)> {
        let dist2 = |p: &Placed| {
            let dx = (p.x as f64 - x).max(x - (p.x + p.w) as f64).max(0.0);
            let dy = (p.y as f64 - y).max(y - (p.y + p.h) as f64).max(0.0);
            dx * dx + dy * dy
        };
        let p = self.visible().into_iter().min_by(|a, b| dist2(a).total_cmp(&dist2(b)))?;
        Some((p.page, (x - p.x as f64) / p.w as f64, (y - p.y as f64) / p.h as f64))
    }

    /// Percentage shown to the reader: at 100 an inch is 96 logical pixels.
    pub fn percent(&self) -> f64 {
        self.scale / self.dpi * 75.0
    }

    /// Returns whether it came to an end, to the sides and up or down.
    pub fn scroll(&mut self, dx: f64, dy: f64) -> [bool; 2] {
        self.x += dx;
        self.y += dy;
        self.settle()
    }

    /// The page in the middle of the screen after scrolling down this far.
    pub fn page_after(&self, dy: f64) -> usize {
        let (mut row, mut y) = (self.row_start(self.page), self.y + self.h / 2.0 + dy);
        for _ in 0..100 {
            let h = self.row_size(row).1 + self.gap();
            if y >= h {
                if let Some(nr) = self.next_row(row) {
                    y -= h;
                    row = nr;
                } else {
                    break;
                }
            } else if y < 0.0 {
                if let Some(pr) = self.prev_row(row) {
                    row = pr;
                    y += self.row_size(row).1 + self.gap();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        row
    }

    /// Bring the position back to where there is something to see. Returns
    /// whether it was past that, to the sides and up or down.
    fn settle(&mut self) -> [bool; 2] {
        if self.count == 0 {
            return [true; 2];
        }
        let mut hit = [false; 2];
        let gap = self.gap();
        if self.y == f64::MIN {
            (self.page, self.y) = (0, -self.margin());
        }
        self.page = self.row_start(self.page);
        loop {
            let h = self.row_size(self.page).1;
            if self.y >= h + gap {
                if let Some(nr) = self.next_row(self.page) {
                    self.y -= h + gap;
                    self.page = nr;
                    continue;
                }
            } else if self.y < 0.0 {
                if let Some(pr) = self.prev_row(self.page) {
                    self.page = pr;
                    self.y += self.row_size(self.page).1 + gap;
                    continue;
                }
            }
            break;
        }
        // The last screenful.
        let (mut p, mut rest) = (self.row_start(self.count - 1), self.h - self.margin());
        loop {
            let h = self.row_size(p).1;
            if h >= rest || p == 0 {
                let end = h - rest;
                self.end = ((p as f64 + (end / h).max(0.0)) / self.count as f64).clamp(0.0, 1.0);
                if p == 0 && end < -self.margin() {
                    // All of it fits: center it.
                    let down = (self.align.1 + 1) as f64 / 2.0;
                    (self.page, self.y) = (0, -self.margin() + (end + self.margin()) * down);
                    hit[1] = true;
                } else if (self.page, self.y) > (p, end) {
                    (self.page, self.y) = (p, end);
                    hit[1] = true;
                }
                break;
            }
            rest -= h + gap;
            let Some(pr) = self.prev_row(p) else { break };
            p = pr;
        }
        if self.page == 0 && self.y < -self.margin() && !self.fits() {
            self.y = -self.margin();
            hit[1] = true;
        }
        let mut widest = 0.0f64;
        let mut row = self.row_start(self.page);
        let mut yy = -self.y.round();
        while yy < self.h && row < self.count {
            let (rw, rh) = self.row_size(row);
            if yy + rh > 0.0 {
                widest = widest.max(rw);
            }
            yy += rh + gap;
            let Some(nr) = self.next_row(row) else { break };
            row = nr;
        }
        let room = ((widest - self.w) / 2.0 + self.margin()).max(0.0);
        let x = if widest <= self.w {
            -self.align.0 as f64 * ((self.w - widest) / 2.0 - self.margin()).max(0.0)
        } else { self.x.clamp(-room, room)
        };
        hit[0] = x != self.x;
        self.x = x;
        hit
    }

    /// Whether the whole document fits in the height.
    fn fits(&self) -> bool {
        if self.count == 0 {
            return true;
        }
        let mut rest = self.h - 2.0 * self.margin();
        let mut row = 0usize;
        loop {
            rest -= self.row_size(row).1 + if row > 0 { self.gap() } else { 0.0 };
            if rest < 0.0 {
                return false;
            }
            let Some(nr) = self.next_row(row) else { break };
            row = nr;
        }
        true
    }

    pub fn visible(&self) -> Vec<Placed> {
        let mut out = Vec::new();
        if self.count == 0 {
            return out;
        }
        let mut y = -self.y.round();
        let mut row = self.row_start(self.page);
        while y < self.h && row < self.count {
            let (rw, rh) = self.row_size(row);
            let rx = ((self.w - rw) / 2.0 - self.x).round();
            if y + rh > 0.0 {
                let (a, b) = self.row_pages(row);
                let (wa, ha) = self.size(a);
                let ya = y + ((rh - ha) * 0.5).round();
                out.push(Placed { page: a, x: rx as i32, y: ya as i32, w: wa as i32, h: ha as i32 });
                if let Some(bp) = b {
                    let (wb, hb) = self.size(bp);
                    let yb = y + ((rh - hb) * 0.5).round();
                    let xb = rx + wa + self.gap();
                    out.push(Placed { page: bp, x: xb as i32, y: yb as i32, w: wb as i32, h: hb as i32 });
                }
            }
            y += rh + self.gap();
            let Some(nr) = self.next_row(row) else { break };
            row = nr;
        }
        out
    }

    /// Size in pixels a page has at the current scale.
    pub fn page_size(&self, page: usize) -> (i32, i32) {
        let (w, h) = self.size(page);
        (w as i32, h as i32)
    }

    /// The page the reader is on: the one across the upper part of the screen.
    pub fn current(&self) -> usize {
        let line = self.h / 3.0;
        self.visible().iter().find(|p| ((p.y + p.h) as f64) > line).map_or(self.page, |p| p.page)
    }

    pub fn spot(&self) -> Spot {
        if self.y == f64::MIN {
            return Spot { page: 0, y: 0.0 };
        }
        Spot { page: self.page, y: self.y / self.row_size(self.page).1 }
    }

    pub fn go(&mut self, s: Spot) {
        self.page = self.row_start(s.page.min(self.count.saturating_sub(1)));
        self.y = s.y * self.row_size(self.page).1;
        self.settle();
    }

    /// Show a page from its top.
    pub fn go_page(&mut self, page: usize) {
        self.page = self.row_start(page.min(self.count.saturating_sub(1)));
        self.y = if self.page == 0 { -self.margin() } else { -self.gap() };
        self.settle();
    }

    /// Bring a box on a page, in points from its top left, into sight.
    pub fn reveal(&mut self, page: usize, b: [f32; 4]) {
        let b = b.map(|v| v as f64 * self.scale);
        let seen = |p: &Placed| p.page == page && p.y as f64 + b[1] >= self.margin() && p.y as f64 + b[3] <= self.h - self.margin();
        if !self.visible().iter().any(seen) {
            self.page = page.min(self.count.saturating_sub(1));
            self.y = b[1] - self.h * 0.35;
            self.settle();
        }
        if let Some(p) = self.visible().into_iter().find(|p| p.page == page) {
            let (l, r) = (p.x as f64 + b[0] - self.margin(), p.x as f64 + b[2] + self.margin());
            if l < 0.0 || r > self.w {
                self.x += if l < 0.0 || r - l > self.w { l } else { r - self.w };
                self.settle();
            }
        }
    }

    /// How far into the document the screen is, from 0 to 1. None if all of
    /// it is in sight.
    pub fn progress(&self) -> Option<f64> {
        let s = self.spot();
        let at = (s.page as f64 + s.y.clamp(0.0, 1.0)) / self.count.max(1) as f64;
        (self.end > 0.0).then(|| (at / self.end).clamp(0.0, 1.0))
    }

    pub fn go_progress(&mut self, f: f64) {
        let at = f.clamp(0.0, 1.0) * self.end * self.count as f64;
        let page = (at as usize).min(self.count.saturating_sub(1));
        self.go(Spot { page, y: at - page as f64 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(count: usize) -> View {
        let mut v = View::new(count, Box::new(|p| if p == 2 { (300.0, 100.0) } else { (600.0, 800.0) }));
        v.resize(1000.0, 700.0, 1.0);
        v
    }

    #[test]
    fn scrolling_crosses_pages_and_stops_at_the_ends() {
        let mut v = view(1_000_000);
        assert_eq!(v.visible()[0].y, 16);
        v.scroll(0.0, -50.0);
        assert_eq!(v.visible()[0].y, 16);
        let (a, b) = (v.page_size(0).1 + 12, v.page_size(1).1 + 12);
        v.scroll(0.0, 16.0 + (a + b) as f64);
        assert_eq!((v.visible()[0].page, v.visible()[0].y), (2, 0));
        v.scroll(0.0, -1.0);
        assert_eq!(v.visible()[0].page, 2);
        v.scroll(0.0, -20.0);
        assert_eq!(v.visible()[0].page, 1);
        v.go_progress(1.0);
        let last = *v.visible().last().unwrap();
        assert_eq!((last.page, last.y + last.h), (999_999, 700 - 16));
        assert_eq!(v.current(), 999_999);
    }

    #[test]
    fn scrolling_tells_the_ends() {
        let mut v = view(50);
        assert_eq!(v.scroll(0.0, 100.0), [false, false]);
        assert_eq!(v.scroll(5.0, -50.0), [true, false]); // as wide as the screen
        assert_eq!(v.scroll(0.0, -67.0), [false, true]);
        v.go_progress(1.0);
        assert_eq!(v.scroll(0.0, 1.0), [false, true]);
        v.go_page(10);
        v.zoom(3.0, 500.0, 350.0);
        assert_eq!(v.scroll(20.0, 20.0), [false, false]);
        assert_eq!(v.scroll(1e5, 0.0), [true, false]);
    }

    #[test]
    fn tells_where_it_will_stop() {
        let mut v = view(50);
        v.go_page(10);
        for dy in [0.0, 300.0, 5000.0, -5000.0, 1e9, -1e9] {
            let page = v.page_after(dy);
            let spot = v.spot();
            if dy.abs() < 1e6 {
                v.scroll(0.0, dy);
                assert_eq!(v.nearest(500.0, 350.0).unwrap().0, page, "{dy}");
            }
            v.go(spot);
        }
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        let mut v = view(50);
        v.go_page(10);
        v.scroll(0.0, 200.0);
        let (p, u, w) = v.nearest(400.0, 300.0).unwrap();
        for k in [1.5, 2.0, 0.7] {
            v.zoom(k, 400.0, 300.0);
            let n = v.nearest(400.0, 300.0).unwrap();
            assert_eq!(n.0, p);
            assert!((n.1 - u).abs() < 0.002 && (n.2 - w).abs() < 0.002, "{n:?} {u} {w}");
        }
    }

    #[test]
    fn resizing_keeps_the_place_and_small_documents_are_centered() {
        let mut v = view(50);
        v.go_page(20);
        v.scroll(0.0, 300.0);
        let s = v.spot();
        v.resize(500.0, 900.0, 1.5);
        assert_eq!(v.spot().page, s.page);
        assert!((v.spot().y - s.y).abs() < 0.01);
        let mut v = view(1);
        v.set_fit(Fit::Page);
        let p = v.visible()[0];
        assert_eq!((p.y, p.h), (16, 668));
        v.zoom(0.5, 500.0, 350.0);
        let p = v.visible()[0];
        assert!((p.y + p.h / 2 - 350).abs() <= 1, "{p:?}");
    }

    #[test]
    fn two_up_and_book_cover_spreads_place_facing_pages_side_by_side() {
        let mut v = view(6);
        v.set_spread(Spread::TwoUp);
        let vis = v.visible();
        assert!(vis.len() >= 2);
        assert_eq!(vis[0].page, 0);
        assert_eq!(vis[1].page, 1);
        assert_eq!(vis[0].y, vis[1].y);
        assert!(vis[1].x > vis[0].x + vis[0].w);

        v.set_spread(Spread::BookCover);
        v.go_page(0);
        let vis0 = v.visible();
        assert_eq!(vis0[0].page, 0);
        // Page 1 (600x800) and Page 2 (300x100) form the second row below cover page 0,
        // with the shorter page vertically centered inside the row.
        v.go_page(1);
        let vis1 = v.visible();
        assert_eq!(vis1[0].page, 1);
        assert_eq!(vis1[1].page, 2);
        assert!(vis1[1].y >= vis1[0].y && vis1[1].y + vis1[1].h <= vis1[0].y + vis1[0].h);
        assert!(vis1[1].x > vis1[0].x + vis1[0].w);
    }
}
