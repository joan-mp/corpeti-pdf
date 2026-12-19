//! The text of a page: its characters in the order they are drawn, with the
//! spaces and line breaks that their places imply.

use crate::document::Document;
use crate::font::{Char, Font};
use crate::geom::{Matrix, Rect};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextChar {
    /// Where its text starts in [`PageText::text`].
    pub at: u32,
    /// Lines count up in reading order.
    pub line: u32,
    /// Left, top, right and bottom in points, from the top left of the page
    /// as it is shown.
    pub rect: [f32; 4],
}

#[derive(Clone, Debug, Default)]
pub struct PageText {
    pub text: String,
    pub chars: Vec<TextChar>,
}

/// Gathers characters as the page is run.
#[derive(Default)]
pub(crate) struct Collector {
    out: PageText,
    last: Option<Last>,
    /// What has been drawn where, to notice text drawn twice.
    seen: HashSet<(u64, i32, i32)>,
    /// Smallest text worth keeping, on the canvas.
    pub(crate) least: f64,
    scale: f64,
    /// Grows with each text shown, or that could have been: a form that
    /// leaves it as it was has none.
    pub(crate) words: u64,
    /// Whether a form was left out for being nested too deep.
    pub(crate) cut: bool,
}

struct Last {
    /// Where the next character of the line would start.
    end: (f64, f64),
    /// Direction of the line, of length one.
    dir: (f64, f64),
    size: f64,
}

/// Characters kept of a page.
const MOST: usize = 1 << 19;

impl Collector {
    /// For a canvas of `scale` pixels per point.
    pub(crate) fn new(scale: f64) -> Collector {
        // Nobody selects text smaller than a third of a point.
        Collector { scale, least: 0.3 * scale, ..Default::default() }
    }

    pub(crate) fn full(&self) -> bool {
        self.out.chars.len() >= MOST
    }

    /// `m` takes ems to the canvas; `cell` is the character's box in ems;
    /// `down` is for lines written downwards.
    pub(crate) fn push(&mut self, doc: &Document, font: &Arc<Font>, ch: &Char, m: &Matrix, cell: Rect, down: bool, clip: &Rect) {
        let r = m.transform_rect(&cell);
        if !(r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite()) || !r.intersects(clip) || self.full() {
            return;
        }
        let size = if down { m.a.hypot(m.b) } else { m.c.hypot(m.d) * cell.height() }.max(1e-6);
        if size < self.least {
            return;
        }
        let at = self.out.text.len();
        font.text_of(doc, ch, &mut self.out.text);
        if self.out.text.len() == at {
            return;
        }
        let (dx, dy) = if down { (-m.c, -m.d) } else { (m.a, m.b) };
        let n = dx.hypot(dy).max(1e-9);
        let dir = (dx / n, dy / n);
        let (start, end) = if down { (m.apply(0.5, 1.0), m.apply(0.5, 0.0)) } else { (m.apply(0.0, 0.0), m.apply(cell.x1, 0.0)) };
        let blank = self.out.text[at..].chars().all(char::is_whitespace);
        if !blank {
            use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
            let h = BuildHasherDefault::<DefaultHasher>::default().hash_one((&self.out.text[at..], (size as f32).to_bits()));
            let q = size * 0.12;
            let (x, y) = ((start.0 / q).round() as i32, (start.1 / q).round() as i32);
            let twice = (-1..=1).any(|i| (-1..=1).any(|j| self.seen.contains(&(h, x + i, y + j))));
            if twice {
                self.out.text.truncate(at);
                return;
            }
            self.seen.insert((h, x, y));
        }
        let line = self.out.chars.last().map_or(0, |c| c.line);
        let mut sep = None;
        if let Some(l) = &self.last {
            let (gx, gy) = (start.0 - l.end.0, start.1 - l.end.1);
            let along = gx * l.dir.0 + gy * l.dir.1;
            let across = (gx * l.dir.1 - gy * l.dir.0).abs();
            let big = size.max(l.size);
            let turned = dir.0 * l.dir.0 + dir.1 * l.dir.1 < 0.9;
            if turned || across > big * 0.5 || along < -big * 1.5 {
                sep = Some('\n');
            } else if along > size.min(l.size) * 0.17 {
                sep = Some(' ');
            }
        }
        let ends_blank = self.out.text[..at].ends_with(char::is_whitespace);
        let mut at = at;
        match sep {
            Some('\n') => {
                if blank {
                    self.out.text.truncate(at);
                    return; // a line doesn't start with a space
                }
                if ends_blank {
                    // Nor does it end with one.
                    let cut = self.out.text[..at].trim_end_matches(' ').len();
                    self.out.text.replace_range(cut..at, "\n");
                    while self.out.chars.last().is_some_and(|c| c.at as usize >= cut) {
                        self.out.chars.pop();
                    }
                    at = cut + 1;
                } else {
                    self.out.text.insert(at, '\n');
                    at += 1;
                }
            }
            Some(_) if !blank && !ends_blank => {
                self.out.text.insert(at, ' ');
                at += 1;
            }
            _ => {}
        }
        let line = line + (sep == Some('\n')) as u32;
        self.out.chars.push(TextChar { at: at as u32, line, rect: [r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32] });
        self.last = Some(Last { end, dir, size });
    }

    pub(crate) fn finish(mut self) -> PageText {
        let k = (1.0 / self.scale) as f32;
        for c in &mut self.out.chars {
            c.rect = c.rect.map(|v| v * k);
        }
        self.out
    }
}

impl PageText {
    fn end_of(&self, i: usize) -> usize {
        self.chars.get(i).map_or(self.text.len(), |c| c.at as usize)
    }

    /// Text of some characters, with what is between them.
    pub fn slice(&self, r: Range<usize>) -> &str {
        if r.start >= r.end || r.start >= self.chars.len() {
            return "";
        }
        self.text[self.chars[r.start].at as usize..self.end_of(r.end)].trim_end_matches(['\n', ' '])
    }

    /// Boxes that cover some characters, one per line.
    pub fn boxes(&self, r: Range<usize>) -> Vec<[f32; 4]> {
        let mut out: Vec<[f32; 4]> = Vec::new();
        let mut line = u32::MAX;
        for c in &self.chars[r.start.min(self.chars.len())..r.end.min(self.chars.len())] {
            match out.last_mut() {
                Some(b) if line == c.line => *b = [b[0].min(c.rect[0]), b[1].min(c.rect[1]), b[2].max(c.rect[2]), b[3].max(c.rect[3])],
                _ => out.push(c.rect),
            }
            line = c.line;
        }
        out
    }

    /// Character at a point, or the nearest one, and how far it is.
    pub fn nearest(&self, x: f32, y: f32) -> Option<(usize, f32)> {
        let gap = |a: f32, b: f32, v: f32| (a - v).max(v - b).max(0.0);
        let far = |c: &TextChar| gap(c.rect[0], c.rect[2], x).hypot(gap(c.rect[1], c.rect[3], y) * 3.0);
        self.chars.iter().enumerate().map(|(i, c)| (i, far(c))).min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// Whether a point on a character is past its middle, in the direction
    /// its line is written: to the right, to the left or along a column.
    pub fn past_middle(&self, i: usize, x: f32, y: f32) -> bool {
        let Some(c) = self.chars.get(i) else { return false };
        let mid = |c: &TextChar| ((c.rect[0] + c.rect[2]) / 2.0, (c.rect[1] + c.rect[3]) / 2.0);
        let r = self.line(i);
        let (a, b) = (mid(&self.chars[i.max(r.start + 1) - 1]), mid(&self.chars[(i + 1).min(r.end - 1)]));
        let (dx, dy) = if a == b { (1.0, 0.0) } else { (b.0 - a.0, b.1 - a.1) };
        let m = mid(c);
        // Letters of one line differ a little in height: that is no slope.
        if dy.abs() > dx.abs() { (y - m.1) * dy > 0.0 } else { (x - m.0) * dx > 0.0 }
    }

    /// The word around a character.
    pub fn word(&self, i: usize) -> Range<usize> {
        let part = |i: usize| self.text[self.chars[i].at as usize..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '\'' || c == '’');
        if i >= self.chars.len() || !part(i) {
            return i..(i + 1).min(self.chars.len());
        }
        // Between two of a word there is nothing.
        let joined = |a: usize| part(a) && part(a + 1) && !self.text[self.chars[a].at as usize..self.end_of(a + 1)].contains([' ', '\n']);
        let (mut a, mut b) = (i, i + 1);
        while a > 0 && joined(a - 1) {
            a -= 1;
        }
        while b < self.chars.len() && joined(b - 1) {
            b += 1;
        }
        a..b
    }

    /// The line around a character.
    pub fn line(&self, i: usize) -> Range<usize> {
        let Some(l) = self.chars.get(i).map(|c| c.line) else { return i..i };
        self.chars.partition_point(|c| c.line < l)..self.chars.partition_point(|c| c.line <= l)
    }

    /// Where `what` is, whatever its case, accents and line breaks.
    pub fn find(&self, what: &str) -> Vec<Range<usize>> {
        let (what, _) = fold(what);
        let what = what.trim();
        if what.is_empty() {
            return Vec::new();
        }
        let (hay, from) = fold(&self.text);
        let char_at = |byte: usize| {
            let at = from[from.partition_point(|f| f.0 <= byte as u32) - 1].1;
            self.chars.partition_point(|c| c.at <= at).saturating_sub(1)
        };
        hay.match_indices(what).map(|(i, m)| char_at(i)..char_at(i + m.len() - 1) + 1).collect()
    }
}

/// Text as it is compared, and for each character of it where it starts and
/// where it comes from.
fn fold(s: &str) -> (String, Vec<(u32, u32)>) {
    let mut out = String::with_capacity(s.len());
    let mut from = Vec::with_capacity(s.len());
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        // A word cut at the end of a line.
        if (c == '-' || c == '\u{2010}') && it.peek().is_some_and(|n| n.1 == '\n') && out.ends_with(char::is_alphabetic) {
            it.next();
            continue;
        }
        let at = (out.len() as u32, i as u32);
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
                from.push(at);
            }
            continue;
        }
        if c == '\u{ad}' || ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        for l in c.to_lowercase() {
            if let Some(b) = bare(l) {
                out.push(b);
            }
        }
        if out.len() as u32 > at.0 {
            from.push(at);
        }
    }
    (out, from)
}

/// A lower-case letter without its accent; None for a mark by itself.
fn bare(c: char) -> Option<char> {
    Some(match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' | 'ǎ' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        '‘' | '’' => '\'',
        '“' | '”' => '"',
        '\u{2010}' | '\u{2011}' | '–' | '−' => '-',
        '\u{300}'..='\u{36f}' => return None,
        c => c,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(s: &str) -> PageText {
        let mut line = 0;
        let chars = s.char_indices().filter_map(|(i, c)| {
            line += (c == '\n') as u32;
            (c != '\n').then_some(TextChar { at: i as u32, line, rect: [i as f32, line as f32, i as f32 + 1.0, line as f32 + 1.0] })
        });
        PageText { chars: chars.collect(), text: s.into() }
    }

    #[test]
    fn finding_ignores_case_accents_and_breaks() {
        let t = page("La Canción del\npira-\nta, con  DIEZ cañones");
        let hits = |w: &str| t.find(w).into_iter().map(|r| t.slice(r).to_string()).collect::<Vec<_>>();
        assert_eq!(hits("cancion"), ["Canción"]);
        assert_eq!(hits("del pirata"), ["del\npira-\nta"]);
        assert_eq!(hits("con diez CAÑ"), ["con  DIEZ cañ"]);
        assert_eq!(hits("ca"), ["Ca", "ca"]);
        assert!(hits(" ").is_empty() && hits("xyz").is_empty());
    }

    #[test]
    fn words_lines_and_boxes() {
        let t = page("one two\nthree");
        assert_eq!(t.slice(t.word(5)), "two");
        assert_eq!(t.slice(t.line(1)), "one two");
        assert_eq!(t.slice(t.line(9)), "three");
        assert_eq!(t.boxes(4..9), [[4.0, 0.0, 7.0, 1.0], [8.0, 1.0, 10.0, 2.0]]);
        assert_eq!(t.nearest(5.5, 0.5), Some((5, 0.0)));
    }

    #[test]
    fn carets_follow_the_direction_of_the_line() {
        let at = |f: &dyn Fn(f32) -> [f32; 4]| {
            let chars = (0..3).map(|i| TextChar { at: i, line: 0, rect: f(i as f32) }).collect();
            PageText { text: "abc".into(), chars }
        };
        let right = at(&|i| [i, 0.0, i + 1.0, 1.0]);
        let left = at(&|i| [9.0 - i, 0.0, 10.0 - i, 1.0]);
        let down = at(&|i| [0.0, i, 1.0, i + 1.0]);
        for i in 0..3 {
            let f = i as f32;
            assert!(right.past_middle(i, f + 0.9, 0.2) && !right.past_middle(i, f + 0.1, 0.9));
            assert!(left.past_middle(i, 9.1 - f, 0.2) && !left.past_middle(i, 9.9 - f, 0.9));
            assert!(down.past_middle(i, 0.1, f + 0.9) && !down.past_middle(i, 0.9, f + 0.1));
        }
    }
}
