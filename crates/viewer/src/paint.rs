//! Text, shapes and icons for the interface, in logical pixels.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use tiny_skia::{Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

pub type Rgb = [u8; 3];

pub const CANVAS: Rgb = [0x1b, 0x1c, 0x1f];
pub const BAR: Rgb = [0x27, 0x28, 0x2c];
pub const RAISED: Rgb = [0x36, 0x38, 0x3d];
pub const EDGE: Rgb = [0x10, 0x11, 0x13];
pub const TEXT: Rgb = [0xe9, 0xe7, 0xe2];
pub const DIM: Rgb = [0x9d, 0x9e, 0xa4];
pub const ACCENT: Rgb = [0xf0, 0xa3, 0x55];
pub const ALERT: Rgb = [0xf0, 0x7a, 0x6a];
pub const CODE_BG: Rgb = [0x23, 0x25, 0x2a];
pub const OK: Rgb = [0x74, 0xc9, 0x8e];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Style {
    #[default]
    Regular,
    Bold,
    Italic,
    BoldItalic,
    Mono,
    Math,
    MathItalic,
}

/// Fallback font stacks per style; the first face that has a character draws it.
const FACES_REGULAR: &[&str] = &[
    "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
    "/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
    "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
    "C:\\Windows\\Fonts\\segoeui.ttf",
    "/usr/share/fonts/google-noto-sans-cjk-vf-fonts/NotoSansCJK-VF.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/google-noto-vf/NotoSansArabic[wght].ttf",
    "/usr/share/fonts/google-noto-vf/NotoSansHebrew[wght].ttf",
    "/usr/share/fonts/google-noto-emoji-fonts/NotoEmoji-Regular.ttf",
    "/usr/share/fonts/google-noto/NotoSansSymbols2-Regular.ttf",
    "/usr/share/fonts/google-noto-vf/NotoSansSymbols[wght].ttf",
    "/usr/share/fonts/gdouros-symbola/Symbola.ttf",
];

const FACES_BOLD: &[&str] = &[
    "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Bold.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
    "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
    "C:\\Windows\\Fonts\\segoeuib.ttf",
];

const FACES_ITALIC: &[&str] = &[
    "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Italic.ttf",
    "/usr/share/fonts/google-noto-vf/NotoSans-Italic[wght].ttf",
    "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Italic.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Oblique.ttf",
    "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Oblique.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
    "C:\\Windows\\Fonts\\segoeuii.ttf",
];

const FACES_BOLD_ITALIC: &[&str] = &[
    "/usr/share/fonts/liberation-sans-fonts/LiberationSans-BoldItalic.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-BoldOblique.ttf",
    "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-BoldOblique.ttf",
    "/usr/share/fonts/google-noto-vf/NotoSans-Italic[wght].ttf",
    "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Bold.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
    "C:\\Windows\\Fonts\\segoeuiz.ttf",
];

const FACES_MONO: &[&str] = &[
    "/usr/share/fonts/adwaita-mono-fonts/AdwaitaMono-Regular.ttf",
    "/usr/share/fonts/liberation-mono-fonts/LiberationMono-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
    "/usr/share/fonts/google-noto-vf/NotoSansMono[wght].ttf",
    "/System/Library/Fonts/Menlo.ttc",
    "C:\\Windows\\Fonts\\consola.ttf",
];

const FACES_MATH: &[&str] = &[
    "/usr/share/fonts/stix-fonts/STIXTwoMath-Regular.otf",
    "/usr/share/fonts/google-noto/NotoSansMath-Regular.ttf",
    "/usr/share/fonts/stix-fonts/STIXTwoText-Regular.otf",
    "/usr/share/fonts/google-noto-vf/NotoSerif[wght].ttf",
    "/usr/share/fonts/liberation-serif-fonts/LiberationSerif-Regular.ttf",
    "/usr/share/fonts/gdouros-symbola/Symbola.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf",
    "/System/Library/Fonts/Supplemental/STIXGeneral.otf",
    "C:\\Windows\\Fonts\\cambria.ttc",
];

const FACES_MATH_ITALIC: &[&str] = &[
    "/usr/share/fonts/stix-fonts/STIXTwoText-Italic.otf",
    "/usr/share/fonts/google-noto-vf/NotoSerif-Italic[wght].ttf",
    "/usr/share/fonts/liberation-serif-fonts/LiberationSerif-Italic.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSerif-Italic.ttf",
    "/usr/share/fonts/stix-fonts/STIXTwoMath-Regular.otf",
    "/System/Library/Fonts/Supplemental/STIXGeneralItalic.otf",
    "C:\\Windows\\Fonts\\cambriai.ttf",
];

struct FaceStack {
    paths: &'static [&'static str],
    faces: Vec<OnceCell<Option<ttf_parser::Face<'static>>>>,
}

impl FaceStack {
    fn new(paths: &'static [&'static str]) -> Self {
        FaceStack { paths, faces: (0..paths.len()).map(|_| OnceCell::new()).collect() }
    }

    fn face(&self, i: usize) -> Option<&ttf_parser::Face<'static>> {
        self.faces[i]
            .get_or_init(|| {
                let f = std::fs::File::open(self.paths[i]).ok()?;
                // SAFETY: a font of the system, kept for the life of the program.
                let map: &'static memmap2::Mmap = Box::leak(Box::new(unsafe { memmap2::Mmap::map(&f) }.ok()?));
                ttf_parser::Face::parse(map, 0).ok()
            })
            .as_ref()
    }
}

pub struct Fonts {
    stacks: [FaceStack; 7],
    /// Outline at one unit per em, y down, and advance.
    glyphs: RefCell<HashMap<(Style, char), (Option<Path>, f32)>>,
}

impl Default for Fonts {
    fn default() -> Self {
        Fonts {
            stacks: [
                FaceStack::new(FACES_REGULAR),
                FaceStack::new(FACES_BOLD),
                FaceStack::new(FACES_ITALIC),
                FaceStack::new(FACES_BOLD_ITALIC),
                FaceStack::new(FACES_MONO),
                FaceStack::new(FACES_MATH),
                FaceStack::new(FACES_MATH_ITALIC),
            ],
            glyphs: RefCell::new(HashMap::new()),
        }
    }
}

struct Sink(PathBuilder, f32);

impl ttf_parser::OutlineBuilder for Sink {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x * self.1, -y * self.1)
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x * self.1, -y * self.1)
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        let k = self.1;
        self.0.quad_to(a * k, -b * k, x * k, -y * k)
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        let k = self.1;
        self.0.cubic_to(a * k, -b * k, c * k, -d * k, x * k, -y * k)
    }
    fn close(&mut self) {
        self.0.close()
    }
}

impl Fonts {
    fn stack_idx(style: Style) -> usize {
        match style {
            Style::Regular => 0,
            Style::Bold => 1,
            Style::Italic => 2,
            Style::BoldItalic => 3,
            Style::Mono => 4,
            Style::Math => 5,
            Style::MathItalic => 6,
        }
    }

    fn with_style<R>(&self, style: Style, c: char, f: impl FnOnce(&Option<Path>, f32) -> R) -> R {
        if matches!(c, '\u{FE0E}' | '\u{FE0F}' | '\u{200D}' | '\u{200B}') {
            return f(&None, 0.0);
        }
        let mut g = self.glyphs.borrow_mut();
        let e = g.entry((style, c)).or_insert_with(|| {
            let primary = &self.stacks[Self::stack_idx(style)];
            for i in 0..primary.paths.len() {
                let Some(face) = primary.face(i) else { continue };
                let Some(id) = face.glyph_index(c) else { continue };
                let k = 1.0 / face.units_per_em() as f32;
                let mut s = Sink(PathBuilder::new(), k);
                face.outline_glyph(id, &mut s);
                return (s.0.finish(), face.glyph_hor_advance(id).unwrap_or(0) as f32 * k);
            }
            // Fallback to Regular stack (covers CJK/Arabic/Hebrew/symbols for all styles).
            if style != Style::Regular {
                let reg = &self.stacks[0];
                for i in 0..reg.paths.len() {
                    let Some(face) = reg.face(i) else { continue };
                    let Some(id) = face.glyph_index(c) else { continue };
                    let k = 1.0 / face.units_per_em() as f32;
                    let mut s = Sink(PathBuilder::new(), k);
                    face.outline_glyph(id, &mut s);
                    return (s.0.finish(), face.glyph_hor_advance(id).unwrap_or(0) as f32 * k);
                }
            }
            (None, if c.is_control() { 0.0 } else { 0.5 })
        });
        f(&e.0, e.1)
    }

    pub fn char_width(&self, style: Style, c: char, size: f32) -> f32 {
        self.with_style(style, c, |_, w| w * size)
    }

    pub fn outline(&self, style: Style, c: char) -> Option<Path> {
        self.with_style(style, c, |p, _| p.clone())
    }

    pub fn width_styled(&self, style: Style, s: &str, size: f32) -> f32 {
        s.chars().map(|c| self.char_width(style, c, size)).sum()
    }

    pub fn width(&self, s: &str, size: f32) -> f32 {
        self.width_styled(Style::Regular, s, size)
    }

    /// `s`, cut with an ellipsis if it is wider than `max`.
    pub fn elide(&self, s: &str, size: f32, max: f32) -> String {
        let dots = self.width("…", size);
        let (mut w, mut cut) = (0.0, 0);
        for (i, c) in s.char_indices() {
            w += self.char_width(Style::Regular, c, size);
            if w + dots <= max {
                cut = i + c.len_utf8();
            }
            if w > max {
                return format!("{}…", s[..cut].trim_end());
            }
        }
        s.to_string()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Area {
        Area { x, y, w, h }
    }
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Icon {
    Outline,
    Layers,
    Folder,
    Save,
    Minus,
    Plus,
    Fit,
    Minimize,
    Maximize,
    Restore,
    Close,
    Right,
    Down,
    Up,
    Find,
    RotateLeft,
    RotateRight,
    Duplicate,
    Trash,
    Insert,
    Split,
    Annotate,
    Tools,
    Spread,
    SplitPane,
}

/// A piece of interface, placed in logical pixels on the window.
pub struct Painter<'a> {
    pub pix: Pixmap,
    x: f32,
    y: f32,
    k: f32,
    pub fonts: &'a Fonts,
}

fn paint(c: Rgb, a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(Color::from_rgba(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, a).unwrap());
    p.anti_alias = true;
    p
}

impl<'a> Painter<'a> {
    /// `area` is in the window; drawing uses the window's coordinates.
    pub fn new(area: Area, k: f32, fonts: &'a Fonts) -> Painter<'a> {
        let pix = Pixmap::new((area.w * k).ceil().max(1.0) as u32, (area.h * k).ceil().max(1.0) as u32).unwrap();
        Painter { pix, x: area.x, y: area.y, k, fonts }
    }

    fn to_px(&self) -> Transform {
        Transform::from_translate(-self.x, -self.y).post_scale(self.k, self.k)
    }

    pub fn rect(&mut self, a: Area, radius: f32, c: Rgb, alpha: f32) {
        let Some(r) = Rect::from_xywh(a.x, a.y, a.w, a.h) else { return };
        let q = radius.min(a.w / 2.0).min(a.h / 2.0);
        let path = if q <= 0.0 {
            PathBuilder::from_rect(r)
        } else {
            let (l, t, rt, b, c) = (r.left(), r.top(), r.right(), r.bottom(), q * 0.4477);
            let mut p = PathBuilder::new();
            p.move_to(l + q, t);
            p.line_to(rt - q, t);
            p.cubic_to(rt - c, t, rt, t + c, rt, t + q);
            p.line_to(rt, b - q);
            p.cubic_to(rt, b - c, rt - c, b, rt - q, b);
            p.line_to(l + q, b);
            p.cubic_to(l + c, b, l, b - c, l, b - q);
            p.line_to(l, t + q);
            p.cubic_to(l, t + c, l + c, t, l + q, t);
            p.close();
            p.finish().unwrap()
        };
        self.pix.fill_path(&path, &paint(c, alpha), FillRule::Winding, self.to_px(), None);
    }

    /// Draw text with a font style, baseline at `y`; returns where it ends.
    pub fn text_styled(&mut self, style: Style, s: &str, mut x: f32, y: f32, size: f32, c: Rgb) -> f32 {
        let (p, t, fonts) = (paint(c, 1.0), self.to_px(), self.fonts);
        for ch in s.chars() {
            x += fonts.with_style(style, ch, |path, w| {
                if let Some(path) = path {
                    self.pix.fill_path(path, &p, FillRule::Winding, Transform::from_scale(size, size).post_translate(x, y).post_concat(t), None);
                }
                w * size
            });
        }
        x
    }

    /// Draw text with its baseline at `y`; returns where it ends.
    pub fn text(&mut self, s: &str, x: f32, y: f32, size: f32, c: Rgb) -> f32 {
        self.text_styled(Style::Regular, s, x, y, size, c)
    }

    /// Stroke a rounded rectangle outline.
    pub fn stroke_rect(&mut self, a: Area, radius: f32, width: f32, c: Rgb, alpha: f32) {
        let Some(r) = Rect::from_xywh(a.x, a.y, a.w, a.h) else { return };
        let q = radius.min(a.w / 2.0).min(a.h / 2.0);
        let path = if q <= 0.0 {
            PathBuilder::from_rect(r)
        } else {
            let (l, t, rt, b, c) = (r.left(), r.top(), r.right(), r.bottom(), q * 0.4477);
            let mut p = PathBuilder::new();
            p.move_to(l + q, t);
            p.line_to(rt - q, t);
            p.cubic_to(rt - c, t, rt, t + c, rt, t + q);
            p.line_to(rt, b - q);
            p.cubic_to(rt, b - c, rt - c, b, rt - q, b);
            p.line_to(l + q, b);
            p.cubic_to(l + c, b, l, b - c, l, b - q);
            p.line_to(l, t + q);
            p.cubic_to(l, t + c, l + c, t, l + q, t);
            p.close();
            p.finish().unwrap()
        };
        let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        self.pix.stroke_path(&path, &paint(c, alpha), &stroke, self.to_px(), None);
    }

    /// Draw a crisp stroked polyline (used for math radicals, scalable delimiters, accents).
    pub fn polyline(&mut self, pts: &[(f32, f32)], width: f32, c: Rgb, alpha: f32) {
        if pts.len() < 2 {
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(pts[0].0, pts[0].1);
        for &(x, y) in &pts[1..] {
            pb.line_to(x, y);
        }
        if let Some(path) = pb.finish() {
            let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
            self.pix.stroke_path(&path, &paint(c, alpha), &stroke, self.to_px(), None);
        }
    }

    /// Draw a filled polygon (used for arrowheads and highlight quads).
    pub fn fill_poly(&mut self, pts: &[(f32, f32)], c: Rgb, alpha: f32) {
        if pts.len() < 3 {
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(pts[0].0, pts[0].1);
        for &(x, y) in &pts[1..] {
            pb.line_to(x, y);
        }
        pb.close();
        if let Some(path) = pb.finish() {
            self.pix.fill_path(&path, &paint(c, alpha), FillRule::Winding, self.to_px(), None);
        }
    }

    /// Stroke an ellipse inside `a`.
    pub fn stroke_ellipse(&mut self, a: Area, width: f32, c: Rgb, alpha: f32) {
        if a.w <= 0.5 || a.h <= 0.5 {
            return;
        }
        let (cx, cy, rx, ry) = (a.x + a.w * 0.5, a.y + a.h * 0.5, a.w * 0.5, a.h * 0.5);
        let (kx, ky) = (rx * 0.55228475, ry * 0.55228475);
        let mut pb = PathBuilder::new();
        pb.move_to(cx + rx, cy);
        pb.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
        pb.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
        pb.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
        pb.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
        pb.close();
        if let Some(path) = pb.finish() {
            let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
            self.pix.stroke_path(&path, &paint(c, alpha), &stroke, self.to_px(), None);
        }
    }

    /// Draw a filled ellipse inside `a`.
    pub fn fill_ellipse(&mut self, a: Area, c: Rgb, alpha: f32) {
        if a.w <= 0.5 || a.h <= 0.5 {
            return;
        }
        let (cx, cy, rx, ry) = (a.x + a.w * 0.5, a.y + a.h * 0.5, a.w * 0.5, a.h * 0.5);
        let (kx, ky) = (rx * 0.55228475, ry * 0.55228475);
        let mut pb = PathBuilder::new();
        pb.move_to(cx + rx, cy);
        pb.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
        pb.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
        pb.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
        pb.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
        pb.close();
        if let Some(path) = pb.finish() {
            self.pix.fill_path(&path, &paint(c, alpha), FillRule::Winding, self.to_px(), None);
        }
    }

    /// Draw a crisp check mark inside `a`.
    pub fn check(&mut self, a: Area, c: Rgb) {
        let mut p = PathBuilder::new();
        p.move_to(a.x + a.w * 0.22, a.y + a.h * 0.52);
        p.line_to(a.x + a.w * 0.44, a.y + a.h * 0.74);
        p.line_to(a.x + a.w * 0.80, a.y + a.h * 0.28);
        if let Some(p) = p.finish() {
            let stroke = Stroke { width: 1.8, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
            self.pix.stroke_path(&p, &paint(c, 1.0), &stroke, self.to_px(), None);
        }
    }

    /// Composite a premultiplied `Pixmap` scaled to `dst` (`[x, y, w, h]` in logical px) onto `self`.
    pub fn draw_pixmap(&mut self, pix: &Pixmap, dst: Area) {
        if pix.width() == 0 || pix.height() == 0 || dst.w <= 0.0 || dst.h <= 0.0 {
            return;
        }
        let sx = dst.w / pix.width() as f32;
        let sy = dst.h / pix.height() as f32;
        let t = Transform::from_scale(sx, sy).post_translate(dst.x, dst.y).post_concat(self.to_px());
        let paint = tiny_skia::PixmapPaint {
            opacity: 1.0,
            blend_mode: tiny_skia::BlendMode::SourceOver,
            quality: tiny_skia::FilterQuality::Bilinear,
        };
        self.pix.draw_pixmap(0, 0, pix.as_ref(), &paint, t, None);
    }

    /// Text in the middle of an area.
    pub fn label(&mut self, s: &str, a: Area, size: f32, c: Rgb) {
        let w = self.fonts.width(s, size);
        self.text(s, a.x + (a.w - w) / 2.0, a.y + a.h / 2.0 + size * 0.36, size, c);
    }

    pub fn icon(&mut self, i: Icon, a: Area, c: Rgb) {
        let mut p = PathBuilder::new();
        let mut poly = |pts: &[(f32, f32)], close: bool| {
            for (i, &(x, y)) in pts.iter().enumerate() {
                if i == 0 { p.move_to(x, y) } else { p.line_to(x, y) }
            }
            if close {
                p.close();
            }
        };
        match i {
            Icon::Outline => {
                for (y, x) in [(-5.0, -2.5), (0.0, 0.0), (5.0, -2.5)] {
                    poly(&[(x, y), (7.0, y)], false);
                    poly(&[(x - 4.0, y), (x - 3.9, y)], false);
                }
            }
            Icon::Layers => {
                poly(&[(0.0, -6.2), (7.0, -2.2), (0.0, 1.8), (-7.0, -2.2)], true);
                poly(&[(-6.5, 1.6), (0.0, 5.2), (6.5, 1.6)], false);
                poly(&[(-6.5, 4.6), (0.0, 8.0), (6.5, 4.6)], false);
            }
            Icon::Folder => poly(&[(-7.0, 5.5), (-7.0, -5.5), (-2.0, -5.5), (0.0, -3.0), (7.0, -3.0), (7.0, 5.5)], true),
            Icon::Save => {
                poly(&[(-6.0, -6.0), (3.5, -6.0), (6.0, -3.5), (6.0, 6.0), (-6.0, 6.0)], true);
                poly(&[(-3.2, -6.0), (-3.2, -1.8), (2.2, -1.8), (2.2, -6.0)], false);
                poly(&[(-3.4, 6.0), (-3.4, 1.5), (3.4, 1.5), (3.4, 6.0)], false);
            }
            Icon::Minus => poly(&[(-5.0, 0.0), (5.0, 0.0)], false),
            Icon::Plus => {
                poly(&[(-5.0, 0.0), (5.0, 0.0)], false);
                poly(&[(0.0, -5.0), (0.0, 5.0)], false);
            }
            Icon::Fit => {
                for s in [-1.0, 1.0] {
                    poly(&[(7.0 * s, -6.0), (7.0 * s, 6.0)], false);
                    poly(&[(0.8 * s, 0.0), (4.2 * s, 0.0)], false);
                    poly(&[(2.2 * s, -2.2), (4.4 * s, 0.0), (2.2 * s, 2.2)], false);
                }
            }
            Icon::Minimize => poly(&[(-4.5, 4.0), (4.5, 4.0)], false),
            Icon::Maximize => poly(&[(-4.5, -4.5), (4.5, -4.5), (4.5, 4.5), (-4.5, 4.5)], true),
            Icon::Restore => {
                poly(&[(-4.5, -2.0), (2.0, -2.0), (2.0, 4.5), (-4.5, 4.5)], true);
                poly(&[(-1.5, -4.5), (4.5, -4.5), (4.5, 1.5)], false);
            }
            Icon::Close => {
                poly(&[(-4.2, -4.2), (4.2, 4.2)], false);
                poly(&[(4.2, -4.2), (-4.2, 4.2)], false);
            }
            Icon::Right => poly(&[(-1.8, -3.6), (1.8, 0.0), (-1.8, 3.6)], false),
            Icon::Up => poly(&[(-3.6, 1.8), (0.0, -1.8), (3.6, 1.8)], false),
            Icon::Find => {
                let ring: Vec<_> = (0..24).map(|i| (i as f32 * std::f32::consts::TAU / 24.0).sin_cos()).map(|(s, c)| (c * 4.6 - 1.2, s * 4.6 - 1.2)).collect();
                poly(&ring, true);
                poly(&[(2.3, 2.3), (6.0, 6.0)], false);
            }
            Icon::Down => poly(&[(-3.6, -1.8), (0.0, 1.8), (3.6, -1.8)], false),
            Icon::RotateLeft => {
                // Counter-clockwise arc + arrowhead
                let arc: Vec<_> = (0..=14)
                    .map(|i| {
                        let a = -std::f32::consts::FRAC_PI_2 - 0.35 + (i as f32 / 14.0) * (std::f32::consts::TAU * 0.72);
                        (a.cos() * 5.0, a.sin() * 5.0)
                    })
                    .collect();
                poly(&arc, false);
                poly(&[(-5.6, -5.2), (-2.0, -5.0), (-3.8, -1.7)], false);
            }
            Icon::RotateRight => {
                // Clockwise arc + arrowhead
                let arc: Vec<_> = (0..=14)
                    .map(|i| {
                        let a = -std::f32::consts::FRAC_PI_2 + 0.35 - (i as f32 / 14.0) * (std::f32::consts::TAU * 0.72);
                        (a.cos() * 5.0, a.sin() * 5.0)
                    })
                    .collect();
                poly(&arc, false);
                poly(&[(5.6, -5.2), (2.0, -5.0), (3.8, -1.7)], false);
            }
            Icon::Duplicate => {
                poly(&[(-5.0, -2.0), (2.0, -2.0), (2.0, 5.5), (-5.0, 5.5)], true);
                poly(&[(-2.0, -5.5), (5.0, -5.5), (5.0, 2.0)], false);
            }
            Icon::Trash => {
                poly(&[(-5.5, -3.5), (5.5, -3.5)], false);
                poly(&[(-2.2, -3.5), (-2.2, -5.5), (2.2, -5.5), (2.2, -3.5)], false);
                poly(&[(-4.2, -3.5), (-3.6, 5.5), (3.6, 5.5), (4.2, -3.5)], false);
                poly(&[(-1.4, -1.0), (-1.4, 3.2)], false);
                poly(&[(1.4, -1.0), (1.4, 3.2)], false);
            }
            Icon::Insert => {
                poly(&[(-5.0, -5.5), (1.5, -5.5), (4.5, -2.5), (4.5, 5.5), (-5.0, 5.5)], true);
                poly(&[(-2.0, 0.8), (2.0, 0.8)], false);
                poly(&[(0.0, -1.2), (0.0, 2.8)], false);
            }
            Icon::Split => {
                poly(&[(-5.5, -5.5), (5.5, -5.5), (5.5, -1.5), (-5.5, -1.5)], true);
                poly(&[(-5.5, 1.5), (5.5, 1.5), (5.5, 5.5), (-5.5, 5.5)], true);
                poly(&[(0.0, -1.5), (0.0, 1.5)], false);
            }
            Icon::Annotate => {
                // Sleek angled pen / markup nib
                poly(&[(-5.2, 5.2), (-2.0, 4.4), (5.2, -2.8), (2.8, -5.2), (-4.4, 2.0)], true);
                poly(&[(1.0, -3.4), (3.4, -1.0)], false);
            }
            Icon::Tools => {
                // Crisp 3-slider Document Studio glyph
                for &(y, knob_x) in &[(-4.5f32, -2.2f32), (0.0, 2.4), (4.5, -1.0)] {
                    poly(&[(-6.2, y), (knob_x - 2.0, y)], false);
                    poly(&[(knob_x + 2.0, y), (6.2, y)], false);
                    poly(&[(knob_x - 1.8, y - 1.8), (knob_x + 1.8, y - 1.8), (knob_x + 1.8, y + 1.8), (knob_x - 1.8, y + 1.8)], true);
                }
            }
            Icon::Spread => {
                // Two open facing book pages
                poly(&[(-6.6, -5.0), (-0.8, -4.4), (-0.8, 5.2), (-6.6, 4.6)], true);
                poly(&[(0.8, -4.4), (6.6, -5.0), (6.6, 4.6), (0.8, 5.2)], true);
            }
            Icon::SplitPane => {
                // Side-by-side split document panes
                poly(&[(-6.5, -5.2), (6.5, -5.2), (6.5, 5.2), (-6.5, 5.2)], true);
                poly(&[(0.0, -5.2), (0.0, 5.2)], false);
            }
        }
        let Some(p) = p.finish() else { return };
        let stroke = Stroke { width: 1.5, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        let t = Transform::from_translate(a.x + a.w / 2.0, a.y + a.h / 2.0).post_concat(self.to_px());
        self.pix.stroke_path(&p, &paint(c, 1.0), &stroke, t, None);
    }
}

/// The window's pixels, 0x00RRGGBB.
pub struct Frame<'a> {
    pub px: &'a mut [u32],
    pub w: usize,
    pub h: usize,
}

pub fn pack(c: Rgb) -> u32 {
    (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32
}

impl Frame<'_> {
    /// Part of a rectangle that is on the frame: x0, y0, x1, y1.
    pub fn clip(&self, r: [i32; 4]) -> Option<[usize; 4]> {
        let (x0, y0) = (r[0].max(0), r[1].max(0));
        let (x1, y1) = ((r[0] + r[2]).min(self.w as i32), (r[1] + r[3]).min(self.h as i32));
        (x0 < x1 && y0 < y1).then(|| [x0, y0, x1, y1].map(|v| v as usize))
    }

    pub fn fill(&mut self, r: [i32; 4], c: u32) {
        let Some([x0, y0, x1, y1]) = self.clip(r) else { return };
        for row in self.px.chunks_exact_mut(self.w).take(y1).skip(y0) {
            row[x0..x1].fill(c);
        }
    }

    /// Color a rectangle the way a marker does: what is dark stays dark, if
    /// not quite, so that it also shows on black.
    pub fn mark(&mut self, r: [i32; 4], c: Rgb) {
        let Some([x0, y0, x1, y1]) = self.clip(r) else { return };
        let c = c.map(|v| v as u32);
        for row in self.px.chunks_exact_mut(self.w).take(y1).skip(y0) {
            for d in &mut row[x0..x1] {
                let mix = |shift: u32, c: u32| {
                    let v = *d >> shift & 255;
                    ((v * c * 4 + (255 - v) * c) / 1020) << shift
                };
                *d = mix(16, c[0]) | mix(8, c[1]) | mix(0, c[2]);
            }
        }
    }

    /// Put a piece of interface at a position in pixels.
    pub fn over(&mut self, pix: &Pixmap, x: i32, y: i32) {
        let (w, h) = (pix.width() as i32, pix.height() as i32);
        let Some([x0, y0, x1, y1]) = self.clip([x, y, w, h]) else { return };
        let src = pix.data().as_chunks::<4>().0;
        for py in y0..y1 {
            let a = ((py as i32 - y) * w + x0 as i32 - x) as usize;
            let row = &mut self.px[py * self.w + x0..py * self.w + x1];
            for (d, s) in row.iter_mut().zip(&src[a..]) {
                let top = u32::from_be_bytes(*s) >> 8;
                *d = match s[3] {
                    0 => continue,
                    255 => top,
                    a => {
                        let k = 256 - (a as u32 + (a >> 7) as u32);
                        let rb = ((*d & 0xff00ff) * k >> 8) & 0xff00ff;
                        let g = ((*d & 0xff00) * k >> 8) & 0xff00;
                        top + (rb | g)
                    }
                };
            }
        }
    }
}
