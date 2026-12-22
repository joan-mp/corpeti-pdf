//! Links, marks and how a page wants to be shown at first (8.3.4).

/// The text of annotations taken apart. What is not known is kept.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Node {
    List(Vec<Node>),
    Text(String),
    Word(String),
}

/// Lists within lists are read this deep.
const DEEP: usize = 32;

/// Also gives whether every list that begins ends as well.
pub(super) fn parse(s: &str) -> (Vec<Node>, bool) {
    let mut open: Vec<Vec<Node>> = vec![Vec::new()];
    let mut whole = true;
    // How many lists are open that are too deep.
    let mut deeper = 0usize;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        let node = match c {
            '(' if open.len() > DEEP => {
                deeper += 1;
                whole = false;
                continue;
            }
            '(' => {
                open.push(Vec::new());
                continue;
            }
            ')' if deeper > 0 => {
                deeper -= 1;
                continue;
            }
            ')' => match open.pop() {
                Some(l) if !open.is_empty() => Node::List(l),
                l => {
                    open.extend(l);
                    whole = false;
                    continue;
                }
            },
            '"' => {
                let mut t = String::new();
                loop {
                    match it.next() {
                        None => {
                            whole = false;
                            break;
                        }
                        Some('"') => break,
                        Some('\\') => escape(&mut it, &mut t),
                        Some(c) => t.push(c),
                    }
                }
                Node::Text(t)
            }
            c if c.is_whitespace() || c == '\0' => continue,
            c => {
                let mut w = String::from(c);
                while let Some(&c) = it.peek().filter(|c| !c.is_whitespace() && !matches!(c, '(' | ')' | '"' | '\0')) {
                    w.push(c);
                    it.next();
                }
                Node::Word(w)
            }
        };
        if let Some(l) = open.last_mut() {
            l.push(node);
        }
    }
    whole &= open.len() == 1 && deeper == 0;
    while open.len() > 1 {
        let l = open.pop().unwrap_or_default();
        if let Some(o) = open.last_mut() {
            o.push(Node::List(l));
        }
    }
    (open.pop().unwrap_or_default(), whole)
}

/// The specification only knows \", programs write more. What none of them
/// writes is a backslash like any other.
fn escape(it: &mut std::iter::Peekable<std::str::Chars>, t: &mut String) {
    let known = match it.peek() {
        Some('"') => '"',
        Some('\\') => '\\',
        Some('n') => '\n',
        Some('r') => '\r',
        Some('t') => '\t',
        _ => return t.push('\\'),
    };
    it.next();
    t.push(known);
}

pub(super) fn format(nodes: &[Node]) -> String {
    fn put(n: &Node, s: &mut String) {
        match n {
            Node::Word(w) => s.push_str(w),
            Node::Text(t) => quote(t, s),
            Node::List(l) => {
                s.push('(');
                for (i, n) in l.iter().enumerate() {
                    if i > 0 {
                        s.push(' ');
                    }
                    put(n, s);
                }
                s.push(')');
            }
        }
    }
    let mut s = String::new();
    for n in nodes {
        put(n, &mut s);
        s.push('\n');
    }
    s
}

fn quote(t: &str, s: &mut String) {
    s.push('"');
    for c in t.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            '\t' => s.push_str("\\t"),
            c if c.is_control() => {}
            c => s.push(c),
        }
    }
    s.push('"');
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Zoom {
    /// As large as the window, whatever that does to its shape.
    Stretch,
    /// A pixel of it for each of the screen.
    One,
    Width,
    Page,
    Percent(u32),
}

/// Which parts of a page are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Show {
    /// Text and drawings: what the mask has.
    pub ink: bool,
    /// The picture under them.
    pub paper: bool,
    /// Whether the ink has its colours, or is black.
    pub colours: bool,
}

impl Show {
    pub const ALL: Show = Show { ink: true, paper: true, colours: true };
    pub const BLACK: Show = Show { ink: true, paper: false, colours: false };
    pub const INK: Show = Show { ink: true, paper: false, colours: true };
    pub const PAPER: Show = Show { ink: false, paper: true, colours: true };
}

/// In pixels from the lower left of the page as it is shown.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// Left, bottom, right and top.
    Rect([i32; 4]),
    Oval([i32; 4]),
    Text([i32; 4]),
    Poly(Vec<(i32, i32)>),
    Line((i32, i32), (i32, i32)),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Border {
    None,
    Xor,
    Plain([u8; 3]),
    /// As if cut into the page, or lying on it, this many pixels.
    In(i32),
    Out(i32),
    EdgeIn(i32),
    EdgeOut(i32),
}

/// A place on a page that leads somewhere, or is marked, or both.
#[derive(Clone, Debug, PartialEq)]
pub struct Area {
    /// An address, or one within the document after `#`. Empty if none.
    pub url: String,
    pub comment: String,
    pub shape: Shape,
    pub border: Border,
    /// The border is there even if the mouse is not.
    pub always: bool,
    /// Colour and how much of it, from 0 to 1.
    pub marked: Option<([u8; 3], f32)>,
    pub arrow: bool,
    pub width: i32,
    pub line: [u8; 3],
    /// Of a text.
    pub back: Option<[u8; 3]>,
    pub text: [u8; 3],
    /// A text that is shown only when it is asked for.
    pub pin: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notes {
    /// Around the page.
    pub background: Option<[u8; 3]>,
    pub zoom: Option<Zoom>,
    pub show: Option<Show>,
    /// From -1, left and top, to 1.
    pub align: Option<(i32, i32)>,
    pub areas: Vec<Area>,
}

fn colour(n: Option<&Node>) -> Option<[u8; 3]> {
    let Some(Node::Word(w) | Node::Text(w)) = n else { return None };
    let v = u32::from_str_radix(w.strip_prefix('#').filter(|h| h.len() == 6)?, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

fn number(n: Option<&Node>) -> Option<i32> {
    let Some(Node::Word(w)) = n else { return None };
    // Far outside of any page the sums would not fit.
    w.parse::<i64>().ok().map(|v| v.clamp(-1 << 24, 1 << 24) as i32)
}

fn word(n: Option<&Node>) -> &str {
    match n {
        Some(Node::Word(w)) => w,
        _ => "",
    }
}

fn string(n: Option<&Node>) -> Option<String> {
    match n {
        Some(Node::Text(t) | Node::Word(t)) => Some(t.clone()),
        _ => None,
    }
}

impl Notes {
    pub fn read(text: &str) -> Notes {
        let mut out = Notes::default();
        for n in parse(text).0 {
            let Node::List(l) = n else { continue };
            match word(l.first()) {
                "background" => out.background = colour(l.get(1)).or(out.background),
                "zoom" => {
                    out.zoom = match word(l.get(1)) {
                        "stretch" => Some(Zoom::Stretch),
                        "one2one" => Some(Zoom::One),
                        "width" => Some(Zoom::Width),
                        "page" => Some(Zoom::Page),
                        z => z.strip_prefix('d').and_then(|d| d.parse().ok()).filter(|d| (1..=999).contains(d)).map(Zoom::Percent).or(out.zoom),
                    }
                }
                "mode" => {
                    out.show = match word(l.get(1)) {
                        "color" => Some(Show::ALL),
                        "bw" => Some(Show::BLACK),
                        "fore" => Some(Show::INK),
                        // The specification says black, programs back.
                        "black" | "back" => Some(Show::PAPER),
                        _ => out.show,
                    }
                }
                "align" => {
                    let at = |n| match word(n) {
                        "left" | "top" => -1,
                        "right" | "bottom" => 1,
                        _ => 0,
                    };
                    out.align = Some((at(l.get(1)), at(l.get(2))));
                }
                "maparea" => out.areas.extend(area(&l)),
                _ => {}
            }
        }
        out
    }
}

fn area(l: &[Node]) -> Option<Area> {
    let url = match l.get(1)? {
        Node::List(u) if word(u.first()) == "url" => string(u.get(1))?,
        n => string(Some(n))?,
    };
    let Node::List(s) = l.get(3)? else { return None };
    let n: Vec<i32> = s[1..].iter().map_while(|n| number(Some(n))).collect();
    let square = || match n[..] {
        [x, y, w, h, ..] if w >= 0 && h >= 0 => Some([x, y, x + w, y + h]),
        _ => None,
    };
    let shape = match word(s.first()) {
        "rect" => Shape::Rect(square()?),
        "oval" => Shape::Oval(square()?),
        "text" => Shape::Text(square()?),
        "poly" if n.len() >= 6 => Shape::Poly(n.chunks_exact(2).map(|p| (p[0], p[1])).collect()),
        "line" if n.len() >= 4 => Shape::Line((n[0], n[1]), (n[2], n[3])),
        _ => return None,
    };
    let mut a = Area {
        url,
        comment: string(l.get(2)).unwrap_or_default(),
        shape,
        border: Border::None,
        always: false,
        marked: None,
        arrow: false,
        width: 1,
        line: [0; 3],
        back: None,
        text: [0; 3],
        pin: false,
    };
    let mut how_much = 0.5;
    for n in &l[4..] {
        let Node::List(o) = n else { continue };
        let thick = || number(o.get(1)).unwrap_or(1).clamp(1, 32);
        match word(o.first()) {
            "none" => a.border = Border::None,
            "xor" => a.border = Border::Xor,
            "border" => a.border = colour(o.get(1)).map_or(a.border, Border::Plain),
            "shadow_in" => a.border = Border::In(thick()),
            "shadow_out" => a.border = Border::Out(thick()),
            "shadow_ein" => a.border = Border::EdgeIn(thick()),
            "shadow_eout" => a.border = Border::EdgeOut(thick()),
            "border_avis" => a.always = true,
            "hilite" => a.marked = colour(o.get(1)).map(|c| (c, 0.0)),
            "opacity" => how_much = number(o.get(1)).unwrap_or(50).clamp(0, 100) as f32 / 100.0,
            "arrow" => a.arrow = true,
            "width" => a.width = thick(),
            "lineclr" => a.line = colour(o.get(1)).unwrap_or(a.line),
            "backclr" => a.back = colour(o.get(1)),
            "textclr" => a.text = colour(o.get(1)).unwrap_or(a.text),
            "pushpin" => a.pin = true,
            _ => {}
        }
    }
    if let Some(m) = &mut a.marked {
        m.1 = how_much;
    }
    Some(a)
}

impl Shape {
    /// Left, bottom, right and top.
    pub fn bounds(&self) -> [i32; 4] {
        let of = |p: &[(i32, i32)]| {
            let x = p.iter().map(|p| p.0);
            let y = p.iter().map(|p| p.1);
            [x.clone().min().unwrap_or(0), y.clone().min().unwrap_or(0), x.max().unwrap_or(0), y.max().unwrap_or(0)]
        };
        match self {
            Shape::Rect(r) | Shape::Oval(r) | Shape::Text(r) => *r,
            Shape::Poly(p) => of(p),
            Shape::Line(a, b) => of(&[*a, *b]),
        }
    }

    /// Whether a point is in it, or for a line within `near` of it.
    pub fn has(&self, x: f64, y: f64, near: f64) -> bool {
        match self {
            Shape::Rect(r) | Shape::Text(r) => x >= r[0] as f64 && y >= r[1] as f64 && x <= r[2] as f64 && y <= r[3] as f64,
            Shape::Oval(r) => {
                let [a, b, c, d] = r.map(f64::from);
                let (rx, ry) = (((c - a) / 2.0).max(0.5), ((d - b) / 2.0).max(0.5));
                ((x - (a + c) / 2.0) / rx).powi(2) + ((y - (b + d) / 2.0) / ry).powi(2) <= 1.0
            }
            Shape::Poly(p) => {
                let mut inside = false;
                for (i, &(x1, y1)) in p.iter().enumerate() {
                    let (x0, y0) = p[(i + p.len() - 1) % p.len()];
                    let [x0, y0, x1, y1] = [x0, y0, x1, y1].map(f64::from);
                    inside ^= (y0 > y) != (y1 > y) && x < x0 + (y - y0) / (y1 - y0) * (x1 - x0);
                }
                inside
            }
            Shape::Line(a, b) => {
                let [ax, ay, bx, by] = [a.0, a.1, b.0, b.1].map(f64::from);
                let (dx, dy) = (bx - ax, by - ay);
                let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy).max(1e-9)).clamp(0.0, 1.0);
                (ax + t * dx - x).hypot(ay + t * dy - y) <= near
            }
        }
    }
}

impl Area {
    /// As it is written in a file.
    pub fn text(&self) -> String {
        let hex = |c: [u8; 3]| format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2]);
        let mut s = String::from("(maparea ");
        quote(&self.url, &mut s);
        s.push(' ');
        quote(&self.comment, &mut s);
        let square = |r: &[i32; 4]| format!("{} {} {} {}", r[0], r[1], r[2] - r[0], r[3] - r[1]);
        s += &match &self.shape {
            Shape::Rect(r) => format!(" (rect {})", square(r)),
            Shape::Oval(r) => format!(" (oval {})", square(r)),
            Shape::Text(r) => format!(" (text {})", square(r)),
            Shape::Poly(p) => format!(" (poly{})", p.iter().map(|p| format!(" {} {}", p.0, p.1)).collect::<String>()),
            Shape::Line(a, b) => format!(" (line {} {} {} {})", a.0, a.1, b.0, b.1),
        };
        s += &match self.border {
            Border::None => " (none)".into(),
            Border::Xor => " (xor)".into(),
            Border::Plain(c) => format!(" (border {})", hex(c)),
            Border::In(n) => format!(" (shadow_in {n})"),
            Border::Out(n) => format!(" (shadow_out {n})"),
            Border::EdgeIn(n) => format!(" (shadow_ein {n})"),
            Border::EdgeOut(n) => format!(" (shadow_eout {n})"),
        };
        if self.always {
            s += " (border_avis)";
        }
        if let Some((c, a)) = self.marked {
            s += &format!(" (hilite {}) (opacity {})", hex(c), (a * 100.0).round());
        }
        if let Shape::Line(..) = self.shape {
            s += if self.arrow { " (arrow)" } else { "" };
            s += &format!(" (width {}) (lineclr {})", self.width, hex(self.line));
        }
        if let Shape::Text(_) = self.shape {
            if let Some(c) = self.back {
                s += &format!(" (backclr {})", hex(c));
            }
            s += &format!(" (textclr {})", hex(self.text));
            s += if self.pin { " (pushpin)" } else { "" };
        }
        s + ")\n"
    }
}

/// The addresses of all areas, to be changed.
pub(super) fn urls(nodes: &mut [Node]) -> impl Iterator<Item = &mut String> {
    nodes.iter_mut().filter_map(|n| {
        let Node::List(l) = n else { return None };
        if word(l.first()) != "maparea" {
            return None;
        }
        match l.get_mut(1)? {
            Node::Text(t) => Some(t),
            Node::List(u) if word(u.first()) == "url" => match u.get_mut(1)? {
                Node::Text(t) => Some(t),
                _ => None,
            },
            _ => None,
        }
    })
}

/// Turn all areas with the page, which is `w` by `h`, a quarter to the left.
pub(super) fn turn(nodes: &mut [Node], h: i32) {
    for n in nodes {
        let Node::List(l) = n else { continue };
        if word(l.first()) != "maparea" {
            continue;
        }
        let Some(Node::List(s)) = l.get_mut(3) else { continue };
        let square = matches!(word(s.first()), "rect" | "oval" | "text");
        let Some(v) = s[1..].iter().map(|n| number(Some(n))).collect::<Option<Vec<i32>>>() else { continue };
        let turned: Vec<i32> = if square {
            let [x, y, w, tall] = v[..] else { continue };
            vec![h - y - tall, x, tall, w]
        } else {
            v.chunks_exact(2).flat_map(|p| [h - p[1], p[0]]).collect()
        };
        s.truncate(1);
        s.extend(turned.into_iter().map(|v| Node::Word(v.to_string())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotations_are_understood() {
        let t = r##"(background #FFEEDD ) (zoom d150) (mode bw) (align left bottom) (unknown (x "y"))
            (maparea (url "#+1" "_blank") "say \"hi\" C:\old \\ \n" (oval 10 20 30 40) (border #ff0000) (border_avis))
            (maparea "" "" (rect 1 2 3 4) (hilite #00FF00) (opacity 30))
            (maparea "" "Note" (text 1 2 3 4) (pushpin) (backclr #FFFF80) (textclr #0000ff) (shadow_out 5))
            (maparea "http://a" "" (line 1 2 30 40) (arrow) (width 3) (lineclr #010203) (none))
            (maparea "" "" (poly 0 0 10 0 0 10) (xor)) (maparea "" "" (rect 1 2)) (maparea (("##;
        let n = Notes::read(t);
        assert_eq!((n.background, n.zoom, n.show, n.align), (Some([255, 238, 221]), Some(Zoom::Percent(150)), Some(Show::BLACK), Some((-1, 1))));
        assert_eq!(n.areas.len(), 5);
        let a = &n.areas[0];
        assert_eq!((a.url.as_str(), a.comment.as_str(), a.border, a.always), ("#+1", "say \"hi\" C:\\old \\ \n", Border::Plain([255, 0, 0]), true));
        assert_eq!(a.shape, Shape::Oval([10, 20, 40, 60]));
        assert!(a.shape.has(25.0, 40.0, 0.0) && !a.shape.has(11.0, 21.0, 0.0));
        assert_eq!(n.areas[1].marked, Some(([0, 255, 0], 0.3)));
        assert!(n.areas[2].pin && n.areas[2].back == Some([255, 255, 128]) && n.areas[2].border == Border::Out(5));
        assert!(n.areas[3].arrow && n.areas[3].width == 3 && n.areas[3].shape.has(15.0, 21.0, 2.0));
        assert!(n.areas[4].shape.has(2.0, 2.0, 0.0) && !n.areas[4].shape.has(8.0, 8.0, 0.0));
        // Written and read again, and after four quarters, it is the same.
        let again: String = n.areas.iter().map(Area::text).collect();
        assert_eq!(Notes::read(&again).areas, n.areas);
        let mut nodes = parse(&again).0;
        for h in [200, 100, 200, 100] {
            turn(&mut nodes, h);
        }
        assert_eq!(Notes::read(&format(&nodes)).areas, n.areas);
    }

    #[test]
    fn nesting_without_end_is_survived() {
        let t = "(".repeat(1 << 20) + "\"" + &")".repeat(1 << 20);
        assert_eq!(Notes::read(&t), Notes::default());
        assert!(Notes::read(&"(maparea \"\" ".repeat(100_000)).areas.is_empty());
    }
}
