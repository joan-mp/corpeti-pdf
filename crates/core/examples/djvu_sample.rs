//! djvu_sample OUT.djvu OLD.djvu: documents that need all a DjVu reader can
//! do. The second one has no directory, as very old files.

use corpeti_core::djvu::{from_pdf, Area, Book, Bookmark, Border, Ink, Leaf, NewPage, Pixels, Shape, Thumbnails};
use corpeti_core::render::{page_matrix, Cancel, Renderer};
use corpeti_core::Document;
use std::fmt::Write;
use std::sync::Arc;

const W: f64 = 420.0;
const H: f64 = 594.0;
const DPI: u16 = 200;
/// Colours are stored for a screen with a gamma of 1.2: who shows them as
/// they are gets a page that is much too dark.
const GAMMA: u8 = 12;

/// One page with this on it.
fn pdf(content: &str, w: f64, h: f64) -> Arc<Document> {
    let font = |n: &str| format!("<</Type/Font/Subtype/Type1/BaseFont/{n}/Encoding/WinAnsiEncoding>>");
    let all = [
        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
        "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
        format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 {w} {h}]/Contents 4 0 R/Resources<</Font<</F {}/B {}>>>>>>", font("Helvetica"), font("Helvetica-Bold")),
        format!("<</Length {}>>stream\n{content}\nendstream", content.len()),
    ];
    let mut s = String::from("%PDF-1.4\n");
    let mut at = Vec::new();
    for (i, o) in all.iter().enumerate() {
        at.push(s.len());
        let _ = write!(s, "{} 0 obj{o}endobj\n", i + 1);
    }
    let x = s.len();
    let _ = write!(s, "xref\n0 5\n0000000000 65535 f \n");
    for a in at {
        let _ = write!(s, "{a:010} 00000 n \n");
    }
    let _ = write!(s, "trailer<</Size 5/Root 1 0 R>>\nstartxref\n{x}\n%%EOF");
    Document::from_bytes(s.into_bytes()).expect("a good PDF")
}

/// Drawn `w` pixels wide.
fn draw(content: &str, size: (f64, f64), w: usize, h: usize) -> Pixels {
    let d = pdf(content, size.0, size.1);
    let page = d.pages.page(&d, 0).expect("page");
    let (m, _, _) = page_matrix(&page, w as f64 / size.0);
    let img = Renderer::new(d.clone()).render_with(&page, m, w as u32, h as u32, &Cancel::default()).expect("drawn");
    let rgb: Vec<u8> = img.pixmap.data().chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    Pixels::from_top(w, h, &rgb)
}

/// So that it looks as it is now once the gamma of the file is applied.
fn stored(mut p: Pixels) -> Pixels {
    p.px.iter_mut().for_each(|v| *v = store(*v));
    p
}

fn store(v: u8) -> u8 {
    (255.0 * (v as f64 / 255.0).powf(22.0 / GAMMA as f64)).round() as u8
}

#[derive(Default)]
struct Sheet {
    /// What is black in the mask.
    ink: String,
    /// Colours for it, and the picture below, as PDF operators.
    colours: String,
    paper: String,
    notes: String,
}

impl Sheet {
    fn text(&mut self, font: &str, size: f64, x: f64, y: f64, s: &str) {
        let s = s.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        let _ = writeln!(self.ink, "BT /{font} {size} Tf {x} {y} Td ({s}) Tj ET");
    }

    fn lines(&mut self, x: f64, mut y: f64, all: &[&str]) {
        for l in all {
            self.text("F", 10.5, x, y, l);
            y -= 15.0;
        }
    }

    fn title(&mut self, s: &str) {
        self.text("B", 20.0, 36.0, H - 60.0, s);
        let _ = writeln!(self.colours, "0.1 0.25 0.6 rg 0 {} {W} 60 re f", H - 80.0);
    }

    /// Add an annotation; `f` can change it. Places are in points.
    fn area(&mut self, url: &str, comment: &str, shape: Shape, f: impl FnOnce(&mut Area)) {
        let mut a = Area::new(url.into(), shape);
        a.comment = comment.into();
        f(&mut a);
        self.notes += &a.text();
    }

    fn page(self) -> NewPage {
        let size = (W, H);
        let d = pdf(&self.ink, W, H);
        let page = d.pages.page(&d, 0).expect("page");
        let mut p = from_pdf(&Renderer::new(d.clone()), &page, DPI, &|_| None).expect("drawn");
        let (w, h) = (p.w as usize, p.h as usize);
        if !self.colours.is_empty() {
            p.ink = Ink::Picture(stored(draw(&format!("0 g 0 0 {W} {H} re f {}", self.colours), size, w.div_ceil(6), h.div_ceil(6))));
        }
        if !self.paper.is_empty() {
            p.paper = Some(stored(draw(&self.paper, size, w.div_ceil(3), h.div_ceil(3))));
        }
        p.gamma = GAMMA;
        p.notes = self.notes;
        p
    }
}

fn px(v: f64) -> i32 {
    (v * DPI as f64 / 72.0).round() as i32
}

/// Left, bottom, width and height in points.
fn rect(x: f64, y: f64, w: f64, h: f64) -> [i32; 4] {
    [px(x), px(y), px(x + w), px(y + h)]
}

fn soft(from: [f64; 3], to: [f64; 3]) -> String {
    let mut s = String::new();
    for i in 0..99 {
        let c: Vec<String> = (0..3).map(|k| format!("{:.3}", from[k] + (to[k] - from[k]) * i as f64 / 98.0)).collect();
        let _ = writeln!(s, "{} rg 0 {} {W} 7 re f", c.join(" "), i * 6);
    }
    s
}

fn main() {
    let out: Vec<String> = std::env::args().skip(1).collect();
    let view = "(background #20304A)\n(zoom page)\n(mode color)\n(align center top)\n(phead \"center::Corpeti DjVu sample\")\n";
    let mut pages: Vec<NewPage> = Vec::new();

    // 1: gamma and layers.
    let mut s = Sheet { notes: view.into(), paper: soft([1.0, 0.93, 0.80], [0.82, 0.92, 1.0]), ..Default::default() };
    s.title("1  Colours and layers");
    s.lines(36.0, 485.0, &[
        "Gamma. This file was made for a screen with a gamma of 1.2. The two",
        "squares are equally grey if that is taken into account. If the right one is",
        "much darker, and the whole page as well, it was ignored.",
    ]);
    // Every other pixel black: half as light, whatever the gamma.
    s.paper += "0.5 0.5 0.5 rg 210 340 90 90 re f\n1 1 1 rg 120 340 90 90 re f\n";
    s.lines(36.0, 300.0, &[
        "Layers. A message on the paper is covered by the block below. It can be",
        "read once the text and drawings are switched off, in the Layers panel.",
        "With the paper switched off, this page is white.",
    ]);
    s.ink += "60 130 300 110 re f\n";
    s.colours += "0.55 0.12 0.12 rg 50 120 320 130 re f\n";
    s.paper += "1 1 1 rg 60 130 300 110 re f 0.75 0 0 rg BT /B 22 Tf 82 188 Td (You found the paper!) Tj ET BT /F 12 Tf 98 160 Td (Only the background layer has this.) Tj ET\n";
    let mut p = s.page();
    if let Some(m) = &mut p.mask {
        let [x0, _, x1, _] = rect(120.0, 340.0, 90.0, 90.0);
        let (top, bottom) = (m.h as i32 - px(430.0), m.h as i32 - px(340.0));
        let old = m.clone();
        *m = corpeti_core::djvu::Bits::draw(m.w, m.h, |x, y| {
            let (a, b) = (x as i32, y as i32);
            if a >= x0 && a < x1 && b >= top && b < bottom { (x + y) % 2 == 0 } else { old.black(x, y) }
        });
    }
    pages.push(p);

    // 2: links and marks.
    let mut s = Sheet { notes: view.into(), paper: soft([0.94, 0.97, 0.94], [1.0, 1.0, 1.0]), ..Default::default() };
    s.title("2  Links and marks");
    let rows = [
        (470.0, "A box that is always there: to page 3"),
        (430.0, "An oval, seen when the mouse is on it: next page"),
        (390.0, "A triangle: back to page 1"),
        (350.0, "A raised button: to a web page"),
        (310.0, "Marked in yellow, with a comment"),
        (270.0, "An arrow, red and 5 pixels wide"),
        (230.0, "A text that is not on the page itself"),
        (160.0, "A pin that opens a note"),
    ];
    for (y, t) in rows {
        s.text("F", 11.0, 150.0, y + 8.0, t);
    }
    s.area("#p0003.djvu", "To the page that lies on its side", Shape::Rect(rect(36.0, 470.0, 90.0, 26.0)), |a| (a.border, a.always) = (Border::Plain([0, 90, 200]), true));
    s.area("#+1", "Next page", Shape::Oval(rect(36.0, 430.0, 90.0, 26.0)), |a| a.border = Border::Xor);
    s.area("#1", "First page", Shape::Poly(vec![(px(36.0), px(390.0)), (px(126.0), px(390.0)), (px(81.0), px(416.0))]), |a| (a.border, a.always) = (Border::Plain([0, 140, 60]), true));
    s.area("https://en.wikipedia.org/wiki/DjVu", "About the format", Shape::Rect(rect(36.0, 350.0, 90.0, 26.0)), |a| (a.border, a.always) = (Border::Out(6), true));
    s.area("", "This comment is only in the annotation.", Shape::Rect(rect(148.0, 312.0, 176.0, 18.0)), |a| a.marked = Some(([255, 220, 0], 0.5)));
    s.area("", "", Shape::Line((px(36.0), px(272.0)), (px(126.0), px(292.0))), |a| (a.arrow, a.width, a.line) = (true, 5, [210, 20, 20]));
    s.area("", "I am an annotation, not part of the page.", Shape::Text(rect(36.0, 190.0, 290.0, 26.0)), |a| (a.border, a.always, a.back, a.text) = (Border::Plain([0; 3]), true, Some([255, 255, 200]), [120, 0, 120]));
    s.area("", "The pin was opened. \"Quotes\", \\ and läuft are fine too.", Shape::Text(rect(36.0, 160.0, 90.0, 26.0)), |a| (a.back, a.pin) = (Some([255, 230, 150]), true));
    s.lines(36.0, 110.0, &["Around the pages the window is dark blue: the file asks for that,", "and for whole pages at first."]);
    pages.push(s.page());

    // 3: stored on its side. The places of links are those of the page as shown.
    let mut s = Sheet { notes: view.into(), paper: soft([1.0, 0.95, 0.95], [1.0, 1.0, 0.92]), ..Default::default() };
    s.title("3  A page stored on its side");
    s.lines(36.0, 485.0, &[
        "The file has this page turned by a quarter and says so. Its text can be",
        "selected, and the link below is exactly on its frame.",
    ]);
    s.ink += "2 w 100 380 220 40 re S\n";
    s.colours += "0 0.45 0.2 rg 90 370 240 60 re f\n";
    s.text("B", 13.0, 150.0, 395.0, "Back to page 2");
    s.area("#p0002.djvu", "Page 2", Shape::Rect(rect(100.0, 380.0, 220.0, 40.0)), |a| a.marked = Some(([0, 200, 90], 0.25)));
    pages.push(on_its_side(s.page()));

    // 4: small pictures.
    let mut s = Sheet { notes: view.into(), ..Default::default() };
    s.title("4  Small pictures of its own");
    s.lines(36.0, 485.0, &[
        "The file comes with small pictures of its pages. They have an orange",
        "band with FROM THE FILE, which is nowhere on the pages: a side bar",
        "without it shows pictures that the program drew itself.",
        "",
        "This page has no pictures, only shapes and one colour for all of them.",
    ]);
    s.colours.clear();
    let mut p = s.page();
    p.ink = Ink::Plain([90, 30, 110].map(store));
    pages.push(p);

    // 5: something to load.
    let mut s = Sheet { notes: view.into(), ..Default::default() };
    s.title("5  Bit by bit");
    s.lines(36.0, 485.0, &["While the file is still being loaded, this picture is blurred at first and gets", "sharper. Pages before it can be read already."]);
    let mut p = s.page();
    let (w, h) = ((p.w as usize).div_ceil(2), (p.h as usize).div_ceil(2));
    let mut n = 1u32;
    let px5 = (0..w * h).flat_map(|i| {
        let (x, y) = ((i % w) as f64 / w as f64, (i / w) as f64 / h as f64);
        n = n.wrapping_mul(1664525).wrapping_add(1013904223);
        if !(0.06..0.94).contains(&x) || !(0.08..0.72).contains(&y) {
            return [255; 3];
        }
        let r = ((x - 0.5) * 9.0).hypot((y - 0.4) * 12.0);
        let v = 0.5 + 0.5 * (r * 5.0 - (y - 0.4).atan2(x - 0.5) * 3.0).sin();
        let grain = (n >> 24) as f64 / 255.0 * 24.0 - 12.0;
        [60.0 + 190.0 * v, 80.0 + 120.0 * x, 220.0 - 150.0 * v * y].map(|c| (c + grain).clamp(0.0, 255.0) as u8)
    });
    p.paper = Some(stored(Pixels { w, h, px: px5.collect() }));
    p.slices = vec![60, 10, 10, 10, 9];
    pages.push(p);

    // The small pictures, with their band.
    let small = pages.iter().enumerate().map(|(i, p)| {
        let one = Book { leaves: vec![Leaf::New(Box::new(p.clone()))], ..Default::default() }.write().expect("written");
        let page = corpeti_core::djvu::Document::from_bytes(one).expect("read").page(0).expect("page");
        let px = page.draw((136, 192), [0, 0, 136, 192], 0);
        let rgb: Vec<u8> = px.iter().flat_map(|c| [(c >> 16) as u8, (c >> 8) as u8, *c as u8]).collect();
        let mut t = Pixels::from_top(136, 192, &rgb);
        let band = draw(&format!("0.95 0.45 0 rg 0 0 136 30 re f 1 1 1 rg BT /B 13 Tf 7 10 Td (FROM THE FILE {}) Tj ET", i + 1), (136.0, 30.0), 136, 30);
        t.px[136 * 3 * 8..][..band.px.len()].copy_from_slice(&band.px);
        t
    });
    let small: Vec<Pixels> = small.collect();

    let mark = |title: &str, level, page: Option<usize>, url: &str| Bookmark { title: title.into(), level, page, url: url.into() };
    let outline = vec![
        mark("What is seen", 0, Some(0), ""),
        mark("Colours and layers", 1, Some(0), ""),
        mark("Links and marks", 1, Some(1), ""),
        mark("What is not", 0, Some(2), ""),
        mark("A page on its side", 1, Some(2), ""),
        mark("Small pictures", 1, Some(3), ""),
        mark("Bit by bit", 1, Some(4), ""),
        mark("About DjVu (web)", 0, None, "https://en.wikipedia.org/wiki/DjVu"),
    ];
    let leaves = pages.into_iter().map(|p| Leaf::New(Box::new(p))).collect();
    let data = Book { leaves, outline, thumbnails: Thumbnails::Given(small), ..Default::default() }.write().expect("written");
    std::fs::write(&out[0], &data).expect("saved");

    // Two pages one after the other and nothing that says so.
    let leaves = (1..=2).map(|n| {
        let mut s = Sheet { paper: soft([1.0; 3], [1.0, 0.95, 0.85]), ..Default::default() };
        s.title(&format!("Page {n} of 2, without a directory"));
        s.lines(36.0, 485.0, &["Very old files with more than one page have no list of what is in them.", "Their pages simply follow each other."]);
        Leaf::New(Box::new(s.page()))
    });
    let data = Book { leaves: leaves.collect(), ..Default::default() }.write().expect("written");
    let mut old: Vec<u8> = Vec::new();
    let mut at = 16;
    while let Some(head) = data.get(at..at + 8) {
        let len = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let end = at + 8 + len + len % 2;
        if &head[..4] == b"FORM" {
            old.extend_from_slice(&data[at..end]);
        }
        at = end;
    }
    let mut file = b"AT&TFORM".to_vec();
    file.extend((old.len() as u32 + 4).to_be_bytes());
    file.extend(b"DJVM");
    file.extend(old);
    std::fs::write(&out[1], file).expect("saved");
}

/// Everything turned a quarter to the right, to be turned back when shown.
fn on_its_side(mut p: NewPage) -> NewPage {
    let turn = |q: &Pixels| {
        let (w, h) = (q.h, q.w);
        // Rows count from the bottom.
        Pixels { w, h, px: (0..w * h).flat_map(|i| { let (x, y) = (i % w, i / w); let at = (x * q.w + (q.w - 1 - y)) * 3; [q.px[at], q.px[at + 1], q.px[at + 2]] }).collect() }
    };
    let (w, h) = (p.w as i32, p.h as i32);
    p.mask = p.mask.map(|m| corpeti_core::djvu::Bits::draw(m.h, m.w, |x, y| m.black(y, m.h - 1 - x)));
    p.paper = p.paper.as_ref().map(turn);
    if let Ink::Picture(q) = &p.ink {
        p.ink = Ink::Picture(turn(q));
    }
    fn zone(z: &mut corpeti_core::djvu::Zone, w: i32) {
        let [x0, y0, x1, y1] = z.rect;
        z.rect = [y0, w - x1, y1, w - x0];
        z.children.iter_mut().for_each(|c| zone(c, w));
    }
    if let Some((_, z)) = &mut p.text {
        zone(z, w);
    }
    (p.w, p.h, p.turns) = (h as u16, w as u16, 1);
    p
}
