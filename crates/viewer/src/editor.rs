//! Clean, soft-wrapped Markdown text editor with undo/redo and subtle syntax tinting.

use crate::paint::{Area, Fonts, Frame, Painter, Rgb, Style, ACCENT, BAR, CANVAS, DIM, EDGE, OK, TEXT};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct UndoEntry {
    text: String,
    caret: usize,
    anchor: usize,
    when: Instant,
    kind: EditKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EditKind {
    Insert,
    Delete,
    Other,
}

#[derive(Clone, Debug)]
struct VisualLine {
    /// Logical 0-based line number.
    line_idx: usize,
    /// True only on the first wrapped segment of a logical line.
    is_first: bool,
    /// Byte range in `self.text`.
    start: usize,
    end: usize,
    /// Whether this line is inside a fenced code block.
    in_code: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct EditorFindHit {
    pub start: usize,
    pub end: usize,
}

pub struct Editor {
    pub text: String,
    /// Byte offset of caret (always on a char boundary).
    pub caret: usize,
    /// Byte offset of selection anchor (equals `caret` when no selection).
    pub anchor: usize,
    /// Desired visual column (in logical px) preserved across Up/Down.
    goal_x: Option<f32>,
    pub scroll_y: f32,
    pub dirty: bool,
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    /// Cached soft-wrapped visual lines for `(wrap_w, font_size, text_ver)`.
    wrap_cache: Vec<VisualLine>,
    wrap_key: (i32, i32, u64),
    text_ver: u64,
    pub saved_at: Option<Instant>,
}

const GUTTER_BG: Rgb = [0x20, 0x21, 0x25];
const ACTIVE_LINE_BG: Rgb = [0x24, 0x26, 0x2c];
const SEL_BG: Rgb = [0x35, 0x52, 0x7c];
const CODE_TINT: Rgb = [0xa8, 0xd4, 0xb8];
const MATH_TINT: Rgb = [0xc2, 0xb0, 0xf0];
const LINK_TINT: Rgb = [0x8c, 0xc2, 0xf2];
const QUOTE_TINT: Rgb = [0xb6, 0xb2, 0xa8];
const MARKER_TINT: Rgb = [0xd4, 0x97, 0x54];

impl Editor {
    pub fn new(text: String) -> Self {
        Editor {
            text,
            caret: 0,
            anchor: 0,
            goal_x: None,
            scroll_y: 0.0,
            dirty: false,
            undo: Vec::new(),
            redo: Vec::new(),
            wrap_cache: Vec::new(),
            wrap_key: (-1, -1, u64::MAX),
            text_ver: 0,
            saved_at: None,
        }
    }

    pub fn version(&self) -> u64 {
        self.text_ver
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        (self.caret != self.anchor).then(|| (self.caret.min(self.anchor), self.caret.max(self.anchor)))
    }

    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection()?;
        Some(self.text[a..b].to_string())
    }

    pub fn word_count(&self) -> usize {
        self.text.split_whitespace().count()
    }

    /// 1-based `(line, col)` of the caret.
    pub fn line_col(&self) -> (usize, usize) {
        let before = &self.text[..self.caret.min(self.text.len())];
        let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let col = before[line_start..].chars().count() + 1;
        (line, col)
    }

    pub fn caret_line_idx(&self) -> usize {
        self.text[..self.caret.min(self.text.len())].bytes().filter(|&b| b == b'\n').count()
    }

    pub fn mark_saved(&mut self) {
        self.dirty = false;
        self.saved_at = Some(Instant::now());
    }

    fn push_undo(&mut self, kind: EditKind) {
        let now = Instant::now();
        let coalesce = kind != EditKind::Other
            && self.undo.last().is_some_and(|u| u.kind == kind && now.duration_since(u.when) < Duration::from_millis(650));
        if !coalesce {
            self.undo.push(UndoEntry { text: self.text.clone(), caret: self.caret, anchor: self.anchor, when: now, kind });
            if self.undo.len() > 200 {
                self.undo.remove(0);
            }
        } else if let Some(last) = self.undo.last_mut() {
            last.when = now;
        }
        self.redo.clear();
    }

    fn bump(&mut self) {
        self.text_ver = self.text_ver.wrapping_add(1);
        self.dirty = true;
        self.goal_x = None;
    }

    /// Replace full text externally (e.g., when clicking a checkbox in Read mode).
    pub fn replace_all(&mut self, new_text: String) {
        if new_text == self.text {
            return;
        }
        self.push_undo(EditKind::Other);
        self.text = new_text;
        self.caret = self.clamp_boundary(self.caret);
        self.anchor = self.clamp_boundary(self.anchor);
        self.bump();
    }

    fn clamp_boundary(&self, idx: usize) -> usize {
        let mut i = idx.min(self.text.len());
        while i > 0 && !self.text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else { return false };
        self.redo.push(UndoEntry {
            text: std::mem::replace(&mut self.text, prev.text),
            caret: self.caret,
            anchor: self.anchor,
            when: Instant::now(),
            kind: EditKind::Other,
        });
        self.caret = prev.caret;
        self.anchor = prev.anchor;
        self.bump();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else { return false };
        self.undo.push(UndoEntry {
            text: std::mem::replace(&mut self.text, next.text),
            caret: self.caret,
            anchor: self.anchor,
            when: Instant::now(),
            kind: EditKind::Other,
        });
        self.caret = next.caret;
        self.anchor = next.anchor;
        self.bump();
        true
    }

    pub fn insert(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let clean = s.replace("\r\n", "\n").replace('\r', "\n");
        let kind = if clean.len() == 1 && !clean.contains('\n') && self.selection().is_none() {
            EditKind::Insert
        } else {
            EditKind::Other
        };
        self.push_undo(kind);
        let (a, b) = (self.caret.min(self.anchor), self.caret.max(self.anchor));
        self.text.replace_range(a..b, &clean);
        self.caret = a + clean.len();
        self.anchor = self.caret;
        self.bump();
    }

    /// Enter key with smart Markdown list continuation.
    pub fn newline(&mut self) {
        if self.selection().is_some() {
            self.insert("\n");
            return;
        }
        let ls = self.line_start(self.caret);
        let before = &self.text[ls..self.caret];
        let indent_len = before.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        let indent = &before[..indent_len];
        let rest = &before[indent_len..];

        // Check for empty list item -> clear the list prefix cleanly
        let continuation: Option<String> = if rest == "- [ ] " || rest == "- [x] " || rest == "- [X] " || rest == "- " || rest == "* " || rest == "+ " || rest == "> " {
            self.push_undo(EditKind::Other);
            self.text.replace_range(ls..self.caret, "");
            self.caret = ls;
            self.anchor = ls;
            self.bump();
            return;
        } else if rest.starts_with("- [ ] ") || rest.starts_with("- [x] ") || rest.starts_with("- [X] ") {
            Some(format!("\n{indent}- [ ] "))
        } else if let Some(first) = rest.chars().next() {
            if matches!(first, '-' | '*' | '+') && rest[1..].starts_with(' ') {
                Some(format!("\n{indent}{first} "))
            } else if rest.starts_with("> ") {
                Some(format!("\n{indent}> "))
            } else {
                let d = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
                if d > 0 && d <= 6 && rest.len() > d + 1 && rest.as_bytes()[d] == b'.' && rest.as_bytes()[d + 1] == b' ' {
                    if rest.len() == d + 2 {
                        self.push_undo(EditKind::Other);
                        self.text.replace_range(ls..self.caret, "");
                        self.caret = ls;
                        self.anchor = ls;
                        self.bump();
                        return;
                    }
                    rest[..d].parse::<usize>().ok().map(|n| format!("\n{indent}{}. ", n + 1))
                } else {
                    None
                }
            }
        } else {
            None
        };

        if let Some(cont) = continuation {
            self.insert(&cont);
        } else if !indent.is_empty() && !rest.is_empty() {
            let nl = format!("\n{indent}");
            self.insert(&nl);
        } else {
            self.insert("\n");
        }
    }

    pub fn backspace(&mut self, word: bool) {
        if let Some((a, b)) = self.selection() {
            self.push_undo(EditKind::Other);
            self.text.replace_range(a..b, "");
            self.caret = a;
            self.anchor = a;
            self.bump();
            return;
        }
        if self.caret == 0 {
            return;
        }
        let target = if word { self.prev_word(self.caret) } else { self.prev_char(self.caret) };
        self.push_undo(if word { EditKind::Other } else { EditKind::Delete });
        self.text.replace_range(target..self.caret, "");
        self.caret = target;
        self.anchor = target;
        self.bump();
    }

    pub fn delete(&mut self, word: bool) {
        if let Some((a, b)) = self.selection() {
            self.push_undo(EditKind::Other);
            self.text.replace_range(a..b, "");
            self.caret = a;
            self.anchor = a;
            self.bump();
            return;
        }
        if self.caret >= self.text.len() {
            return;
        }
        let target = if word { self.next_word(self.caret) } else { self.next_char(self.caret) };
        self.push_undo(if word { EditKind::Other } else { EditKind::Delete });
        self.text.replace_range(self.caret..target, "");
        self.bump();
    }

    pub fn cut(&mut self) -> Option<String> {
        let s = self.selected_text()?;
        let (a, b) = self.selection()?;
        self.push_undo(EditKind::Other);
        self.text.replace_range(a..b, "");
        self.caret = a;
        self.anchor = a;
        self.bump();
        Some(s)
    }

    /// Wrap or unwrap selection (or insert empty wrapper) with Markdown delimiter (`**`, `*`, `` ` ``).
    pub fn wrap_selection(&mut self, delim: &str) {
        self.push_undo(EditKind::Other);
        let dlen = delim.len();
        if let Some((a, b)) = self.selection() {
            let sel = &self.text[a..b];
            // Unwrap if already surrounded outside
            if a >= dlen && b + dlen <= self.text.len() && &self.text[a - dlen..a] == delim && &self.text[b..b + dlen] == delim {
                let inner = sel.to_string();
                self.text.replace_range(a - dlen..b + dlen, &inner);
                self.anchor = a - dlen;
                self.caret = a - dlen + inner.len();
            } else if sel.len() >= dlen * 2 && sel.starts_with(delim) && sel.ends_with(delim) {
                let inner = sel[dlen..sel.len() - dlen].to_string();
                self.text.replace_range(a..b, &inner);
                self.anchor = a;
                self.caret = a + inner.len();
            } else {
                let wrapped = format!("{delim}{sel}{delim}");
                self.text.replace_range(a..b, &wrapped);
                self.anchor = a + dlen;
                self.caret = b + dlen;
            }
        } else {
            let pos = self.caret;
            let both = format!("{delim}{delim}");
            self.text.insert_str(pos, &both);
            self.caret = pos + dlen;
            self.anchor = self.caret;
        }
        self.bump();
    }

    /// Tab / Shift+Tab: indent or outdent selected lines (or insert 2 spaces).
    pub fn indent(&mut self, unindent: bool) {
        if !unindent && self.selection().is_none() {
            self.insert("  ");
            return;
        }
        self.push_undo(EditKind::Other);
        let (a, b) = (self.caret.min(self.anchor), self.caret.max(self.anchor));
        let first_ls = self.line_start(a);
        let last_le = self.line_end(b);
        let slice = self.text[first_ls..last_le].to_string();
        let mut out = String::new();
        for (i, line) in slice.split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
            }
            if unindent {
                if let Some(r) = line.strip_prefix("  ") {
                    out.push_str(r);
                } else if let Some(r) = line.strip_prefix('\t').or_else(|| line.strip_prefix(' ')) {
                    out.push_str(r);
                } else {
                    out.push_str(line);
                }
            } else {
                out.push_str("  ");
                out.push_str(line);
            }
        }
        self.text.replace_range(first_ls..last_le, &out);
        self.anchor = first_ls;
        self.caret = first_ls + out.len();
        self.bump();
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
        self.goal_x = None;
    }

    pub fn move_left(&mut self, word: bool, select: bool) {
        if !select && self.selection().is_some() && !word {
            let a = self.caret.min(self.anchor);
            self.caret = a;
            self.anchor = a;
            self.goal_x = None;
            return;
        }
        self.caret = if word { self.prev_word(self.caret) } else { self.prev_char(self.caret) };
        if !select {
            self.anchor = self.caret;
        }
        self.goal_x = None;
    }

    pub fn move_right(&mut self, word: bool, select: bool) {
        if !select && self.selection().is_some() && !word {
            let b = self.caret.max(self.anchor);
            self.caret = b;
            self.anchor = b;
            self.goal_x = None;
            return;
        }
        self.caret = if word { self.next_word(self.caret) } else { self.next_char(self.caret) };
        if !select {
            self.anchor = self.caret;
        }
        self.goal_x = None;
    }

    pub fn move_home(&mut self, doc: bool, select: bool) {
        self.caret = if doc { 0 } else { self.line_start(self.caret) };
        if !select {
            self.anchor = self.caret;
        }
        self.goal_x = None;
    }

    pub fn move_end(&mut self, doc: bool, select: bool) {
        self.caret = if doc { self.text.len() } else { self.line_end(self.caret) };
        if !select {
            self.anchor = self.caret;
        }
        self.goal_x = None;
    }

    pub fn move_vertical(&mut self, delta_lines: isize, select: bool, fonts: &Fonts, pane_w: f32, zoom: f32) {
        let (size, _, gutter, text_w) = self.metrics(fonts, pane_w, zoom);
        self.ensure_wrap(fonts, text_w, size);
        let vidx = self.visual_line_of(self.caret);
        let cur_x = self.goal_x.unwrap_or_else(|| {
            let vl = &self.wrap_cache[vidx];
            fonts.width_styled(Style::Mono, &self.text[vl.start..self.caret.clamp(vl.start, vl.end)], size)
        });
        self.goal_x = Some(cur_x);
        let target_v = (vidx as isize + delta_lines).clamp(0, self.wrap_cache.len().saturating_sub(1) as isize) as usize;
        let vl = &self.wrap_cache[target_v];
        self.caret = self.byte_at_x(fonts, vl.start, vl.end, cur_x, size);
        let _ = gutter;
        if !select {
            self.anchor = self.caret;
        }
    }

    pub fn goto_line(&mut self, line_idx: usize, fonts: &Fonts, pane_w: f32, pane_h: f32, zoom: f32) {
        let mut cur = 0usize;
        let mut off = 0usize;
        for line in self.text.split_inclusive('\n') {
            if cur == line_idx {
                break;
            }
            off += line.len();
            cur += 1;
        }
        self.caret = off.min(self.text.len());
        self.anchor = self.caret;
        self.goal_x = None;
        self.scroll_to_caret(fonts, pane_w, pane_h, zoom);
    }

    pub fn click(&mut self, fonts: &Fonts, pane: Area, zoom: f32, x: f32, y: f32, times: u32, extend: bool) {
        let off = self.offset_at_point(fonts, pane, zoom, x, y);
        match times {
            2 => {
                let (a, b) = self.word_bounds(off);
                self.anchor = a;
                self.caret = b;
            }
            3 => {
                self.anchor = self.line_start(off);
                let le = self.line_end(off);
                self.caret = if le < self.text.len() { le + 1 } else { le };
            }
            _ => {
                self.caret = off;
                if !extend {
                    self.anchor = off;
                }
            }
        }
        self.goal_x = None;
    }

    pub fn drag_to(&mut self, fonts: &Fonts, pane: Area, zoom: f32, x: f32, y: f32) {
        self.caret = self.offset_at_point(fonts, pane, zoom, x, y);
        self.goal_x = None;
    }

    fn offset_at_point(&mut self, fonts: &Fonts, pane: Area, zoom: f32, x: f32, y: f32) -> usize {
        let (size, lh, gutter, text_w) = self.metrics(fonts, pane.w, zoom);
        self.ensure_wrap(fonts, text_w, size);
        let pad_top = 18.0 * zoom;
        let doc_y = (y - pane.y) + self.scroll_y - pad_top;
        let vidx = ((doc_y / lh).floor() as isize).clamp(0, self.wrap_cache.len().saturating_sub(1) as isize) as usize;
        let vl = &self.wrap_cache[vidx];
        let local_x = (x - pane.x - gutter - 14.0 * zoom).max(0.0);
        self.byte_at_x(fonts, vl.start, vl.end, local_x, size)
    }

    pub fn scroll_to_caret(&mut self, fonts: &Fonts, pane_w: f32, pane_h: f32, zoom: f32) {
        let (size, lh, _, text_w) = self.metrics(fonts, pane_w, zoom);
        self.ensure_wrap(fonts, text_w, size);
        let pad_top = 18.0 * zoom;
        let vidx = self.visual_line_of(self.caret);
        let top = pad_top + vidx as f32 * lh;
        let bot = top + lh;
        let margin = lh * 1.5;
        if top < self.scroll_y + margin {
            self.scroll_y = (top - margin).max(0.0);
        } else if bot > self.scroll_y + pane_h - margin {
            self.scroll_y = (bot - pane_h + margin).max(0.0);
        }
        self.clamp_scroll(pane_h, zoom, lh);
    }

    pub fn total_height(&mut self, fonts: &Fonts, pane_w: f32, zoom: f32) -> f32 {
        let (size, lh, _, text_w) = self.metrics(fonts, pane_w, zoom);
        self.ensure_wrap(fonts, text_w, size);
        18.0 * zoom + self.wrap_cache.len() as f32 * lh + 80.0 * zoom
    }

    pub fn line_count(&self) -> usize {
        self.text.bytes().filter(|&b| b == b'\n').count() + 1
    }

    /// O(1) mapping from an editor `scroll_y` to continuous fractional logical source line.
    pub fn scroll_to_line_frac(&mut self, scroll_y: f32, fonts: &Fonts, pane_w: f32, zoom: f32) -> f32 {
        let (size, lh, _, text_w) = self.metrics(fonts, pane_w, zoom);
        self.ensure_wrap(fonts, text_w, size);
        if self.wrap_cache.is_empty() || scroll_y <= 0.0 {
            return 0.0;
        }
        let vf = (scroll_y / lh).max(0.0);
        let vi = (vf.floor() as usize).min(self.wrap_cache.len() - 1);
        let line_idx = self.wrap_cache[vi].line_idx;
        // Find visual-line span [first_v..=last_v] of this logical line (usually 1..4 wraps)
        let mut first_v = vi;
        while first_v > 0 && self.wrap_cache[first_v - 1].line_idx == line_idx {
            first_v -= 1;
        }
        let mut last_v = vi;
        while last_v + 1 < self.wrap_cache.len() && self.wrap_cache[last_v + 1].line_idx == line_idx {
            last_v += 1;
        }
        let span = (last_v - first_v + 1) as f32;
        let sub = ((vf - first_v as f32) / span).clamp(0.0, 0.999);
        line_idx as f32 + sub
    }

    /// O(log N) mapping from continuous fractional logical source line to editor `scroll_y`.
    pub fn line_frac_to_scroll(&mut self, line_frac: f32, fonts: &Fonts, pane_w: f32, zoom: f32) -> f32 {
        let (size, lh, _, text_w) = self.metrics(fonts, pane_w, zoom);
        self.ensure_wrap(fonts, text_w, size);
        if self.wrap_cache.is_empty() || line_frac <= 0.0 {
            return 0.0;
        }
        let target_ln = line_frac.floor() as usize;
        let sub = line_frac.fract();
        let first_v = self.wrap_cache.partition_point(|vl| vl.line_idx < target_ln);
        if first_v >= self.wrap_cache.len() {
            return self.wrap_cache.len() as f32 * lh;
        }
        let mut last_v = first_v;
        while last_v + 1 < self.wrap_cache.len() && self.wrap_cache[last_v + 1].line_idx == self.wrap_cache[first_v].line_idx {
            last_v += 1;
        }
        let span = (last_v - first_v + 1) as f32;
        (first_v as f32 + sub * span) * lh
    }

    pub fn clamp_scroll(&mut self, pane_h: f32, zoom: f32, lh: f32) {
        let total = 18.0 * zoom + self.wrap_cache.len() as f32 * lh + 80.0 * zoom;
        let max_s = (total - pane_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max_s);
    }

    pub fn scroll_by(&mut self, dy: f32, fonts: &Fonts, pane_w: f32, pane_h: f32, zoom: f32) {
        let (size, lh, _, text_w) = self.metrics(fonts, pane_w, zoom);
        self.ensure_wrap(fonts, text_w, size);
        self.scroll_y += dy;
        self.clamp_scroll(pane_h, zoom, lh);
    }

    pub fn find(&mut self, query: &str, fonts: &Fonts, pane_w: f32, zoom: f32) -> Vec<EditorFindHit> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let (size, _, _, text_w) = self.metrics(fonts, pane_w, zoom);
        self.ensure_wrap(fonts, text_w, size);
        let hay_chars: Vec<(usize, char)> = self.text.char_indices().collect();
        let hay_lc: Vec<char> = hay_chars.iter().flat_map(|(_, c)| c.to_lowercase()).collect();
        let hay_bytes: Vec<usize> = hay_chars
            .iter()
            .flat_map(|&(b, c)| std::iter::repeat_n(b, c.to_lowercase().count()))
            .collect();
        let needle: Vec<char> = q.chars().collect();
        if needle.is_empty() || needle.len() > hay_lc.len() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i + needle.len() <= hay_lc.len() {
            if hay_lc[i..i + needle.len()] == needle[..] {
                let start = hay_bytes[i];
                let end_idx = i + needle.len();
                let end = if end_idx < hay_bytes.len() { hay_bytes[end_idx] } else { self.text.len() };
                out.push(EditorFindHit { start, end });
                i += needle.len();
            } else {
                i += 1;
            }
        }
        out
    }

    /// Returns `(font_size, line_height, gutter_w, text_w)`.
    fn metrics(&self, fonts: &Fonts, pane_w: f32, zoom: f32) -> (f32, f32, f32, f32) {
        let zoom = zoom.clamp(0.6, 2.5);
        let size = 14.2 * zoom;
        let lh = size * 1.54;
        let lines = self.text.bytes().filter(|&b| b == b'\n').count() + 1;
        let digits = lines.to_string().len().max(3);
        let gutter = fonts.width_styled(Style::Mono, &"0".repeat(digits), size * 0.85) + 22.0 * zoom;
        let text_w = (pane_w - gutter - 34.0 * zoom).max(80.0);
        (size, lh, gutter, text_w)
    }

    fn ensure_wrap(&mut self, fonts: &Fonts, text_w: f32, size: f32) {
        let key = (text_w.round() as i32, (size * 10.0).round() as i32, self.text_ver);
        if self.wrap_key == key && !self.wrap_cache.is_empty() {
            return;
        }
        self.wrap_cache.clear();
        let mut line_idx = 0usize;
        let mut in_code = false;
        let mut pos = 0usize;
        let len = self.text.len();

        loop {
            let line_end = self.text[pos..].find('\n').map_or(len, |rel| pos + rel);
            let line = &self.text[pos..line_end];
            let trimmed = line.trim_start();
            let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
            let line_in_code = in_code || is_fence;
            if is_fence {
                in_code = !in_code;
            }

            if line.is_empty() {
                self.wrap_cache.push(VisualLine { line_idx, is_first: true, start: pos, end: pos, in_code: line_in_code });
            } else {
                let mut seg_start = pos;
                let mut is_first = true;
                let mut cur_w = 0.0;
                let mut last_space: Option<usize> = None;
                let mut idx = pos;
                while idx < line_end {
                    let ch = self.text[idx..line_end].chars().next().unwrap();
                    let adv = if ch == '\t' {
                        fonts.char_width(Style::Mono, ' ', size) * 2.0
                    } else {
                        fonts.char_width(Style::Mono, ch, size)
                    };
                    if cur_w + adv > text_w && idx > seg_start {
                        let cut = last_space.filter(|&sp| sp > seg_start).unwrap_or(idx);
                        self.wrap_cache.push(VisualLine { line_idx, is_first, start: seg_start, end: cut, in_code: line_in_code });
                        is_first = false;
                        seg_start = cut;
                        // Re-measure from seg_start..idx
                        cur_w = 0.0;
                        last_space = None;
                        let mut k = seg_start;
                        while k < idx {
                            let c2 = self.text[k..line_end].chars().next().unwrap();
                            cur_w += fonts.char_width(Style::Mono, c2, size);
                            k += c2.len_utf8();
                        }
                    }
                    cur_w += adv;
                    idx += ch.len_utf8();
                    if ch == ' ' {
                        last_space = Some(idx);
                    }
                }
                self.wrap_cache.push(VisualLine { line_idx, is_first, start: seg_start, end: line_end, in_code: line_in_code });
            }

            if line_end == len {
                break;
            }
            pos = line_end + 1;
            line_idx += 1;
        }
        self.wrap_key = key;
    }

    fn visual_line_of(&self, byte_off: usize) -> usize {
        for (i, vl) in self.wrap_cache.iter().enumerate() {
            if byte_off >= vl.start && byte_off <= vl.end {
                // If at wrap boundary between segments of the SAME logical line, prefer next segment if non-empty
                if byte_off == vl.end && i + 1 < self.wrap_cache.len() && self.wrap_cache[i + 1].start == byte_off {
                    continue;
                }
                return i;
            }
        }
        self.wrap_cache.len().saturating_sub(1)
    }

    fn byte_at_x(&self, fonts: &Fonts, start: usize, end: usize, target_x: f32, size: f32) -> usize {
        let mut cx = 0.0;
        let mut off = start;
        for ch in self.text[start..end].chars() {
            let adv = if ch == '\t' {
                fonts.char_width(Style::Mono, ' ', size) * 2.0
            } else {
                fonts.char_width(Style::Mono, ch, size)
            };
            if target_x < cx + adv * 0.5 {
                return off;
            }
            cx += adv;
            off += ch.len_utf8();
        }
        end
    }

    fn prev_char(&self, idx: usize) -> usize {
        if idx == 0 {
            return 0;
        }
        let mut i = idx - 1;
        while i > 0 && !self.text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    fn next_char(&self, idx: usize) -> usize {
        if idx >= self.text.len() {
            return self.text.len();
        }
        let ch = self.text[idx..].chars().next().unwrap();
        idx + ch.len_utf8()
    }

    fn prev_word(&self, mut idx: usize) -> usize {
        while idx > 0 {
            let p = self.prev_char(idx);
            let ch = self.text[p..idx].chars().next().unwrap();
            if !ch.is_whitespace() {
                break;
            }
            idx = p;
        }
        while idx > 0 {
            let p = self.prev_char(idx);
            let ch = self.text[p..idx].chars().next().unwrap();
            if !(ch.is_alphanumeric() || ch == '_') {
                if idx == self.caret {
                    idx = p;
                }
                break;
            }
            idx = p;
        }
        idx
    }

    fn next_word(&self, mut idx: usize) -> usize {
        let len = self.text.len();
        while idx < len {
            let ch = self.text[idx..].chars().next().unwrap();
            if !(ch.is_alphanumeric() || ch == '_') {
                break;
            }
            idx += ch.len_utf8();
        }
        while idx < len {
            let ch = self.text[idx..].chars().next().unwrap();
            if !ch.is_whitespace() {
                break;
            }
            idx += ch.len_utf8();
        }
        idx
    }

    fn word_bounds(&self, idx: usize) -> (usize, usize) {
        let is_w = |c: char| c.is_alphanumeric() || c == '_';
        let mut a = idx;
        while a > 0 {
            let p = self.prev_char(a);
            if !self.text[p..a].chars().next().is_some_and(is_w) {
                break;
            }
            a = p;
        }
        let mut b = idx;
        while b < self.text.len() {
            let ch = self.text[b..].chars().next().unwrap();
            if !is_w(ch) {
                break;
            }
            b += ch.len_utf8();
        }
        (a, b)
    }

    fn line_start(&self, idx: usize) -> usize {
        self.text[..idx].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self, idx: usize) -> usize {
        self.text[idx..].find('\n').map_or(self.text.len(), |r| idx + r)
    }

    /// Paint the editor inside `pane` (logical coords).
    pub fn draw(
        &mut self,
        f: &mut Frame,
        fonts: &Fonts,
        pane: Area,
        k: f32,
        zoom: f32,
        focused: bool,
        find_hits: &[EditorFindHit],
        active_hit: Option<usize>,
    ) {
        if pane.w < 4.0 || pane.h < 4.0 {
            return;
        }
        let (size, lh, gutter, text_w) = self.metrics(fonts, pane.w, zoom);
        self.ensure_wrap(fonts, text_w, size);
        self.clamp_scroll(pane.h, zoom, lh);

        let mut p = Painter::new(pane, k, fonts);
        p.rect(pane, 0.0, CANVAS, 1.0);
        // Subtle gutter background + hairline divider
        p.rect(Area::new(pane.x, pane.y, gutter, pane.h), 0.0, GUTTER_BG, 1.0);
        p.rect(Area::new(pane.x + gutter, pane.y, 1.0, pane.h), 0.0, EDGE, 0.9);

        let pad_top = 18.0 * zoom;
        let text_x = pane.x + gutter + 14.0 * zoom;
        let caret_vl = self.visual_line_of(self.caret);
        let caret_line = self.wrap_cache[caret_vl].line_idx;
        let sel = self.selection();

        let first_v = (((self.scroll_y - pad_top) / lh).floor().max(0.0) as usize).min(self.wrap_cache.len());
        let last_v = (((self.scroll_y + pane.h - pad_top) / lh).ceil().max(0.0) as usize + 1).min(self.wrap_cache.len());

        for vi in first_v..last_v {
            let vl = &self.wrap_cache[vi];
            let y_top = pane.y + pad_top + vi as f32 * lh - self.scroll_y;
            let y_base = y_top + size * 1.05;

            // Active logical line subtle highlight
            if vl.line_idx == caret_line && focused {
                p.rect(Area::new(pane.x + gutter + 1.0, y_top, pane.w - gutter - 1.0, lh), 0.0, ACTIVE_LINE_BG, 0.75);
            }

            // Line number in gutter
            if vl.is_first {
                let num = (vl.line_idx + 1).to_string();
                let nsz = size * 0.84;
                let nw = fonts.width_styled(Style::Mono, &num, nsz);
                let col = if vl.line_idx == caret_line { TEXT } else { [0x66, 0x68, 0x70] };
                p.text_styled(Style::Mono, &num, pane.x + gutter - nw - 10.0 * zoom, y_base - 0.5, nsz, col);
            }

            let seg = &self.text[vl.start..vl.end];

            // Selection highlight
            if let Some((sa, sb)) = sel {
                let seg_end_nl = if vl.end < self.text.len() && self.text.as_bytes()[vl.end] == b'\n' { vl.end + 1 } else { vl.end };
                if sb > vl.start && sa < seg_end_nl {
                    let lo = sa.max(vl.start) - vl.start;
                    let hi = sb.min(vl.end) - vl.start;
                    let x_lo = text_x + measure_mono(fonts, &seg[..lo], size);
                    let mut w_sel = measure_mono(fonts, &seg[lo..hi], size);
                    if sb > vl.end && seg_end_nl > vl.end {
                        w_sel += fonts.char_width(Style::Mono, ' ', size) * 0.6;
                    }
                    p.rect(Area::new(x_lo, y_top + 1.0, w_sel.max(3.0), lh - 2.0), 2.0, SEL_BG, 0.9);
                }
            }

            // Find match highlights
            for (hi_idx, hit) in find_hits.iter().enumerate() {
                if hit.end > vl.start && hit.start < vl.end {
                    let lo = hit.start.max(vl.start) - vl.start;
                    let hi = hit.end.min(vl.end) - vl.start;
                    let x_lo = text_x + measure_mono(fonts, &seg[..lo], size);
                    let w_hi = measure_mono(fonts, &seg[lo..hi], size);
                    let col = if active_hit == Some(hi_idx) { ACCENT } else { [0x6e, 0x5a, 0x24] };
                    p.rect(Area::new(x_lo - 1.0, y_top + 1.0, w_hi + 2.0, lh - 2.0), 2.5, col, 0.78);
                }
            }

            // Draw tinted Markdown text
            let line_full = &self.text[self.line_start(vl.start)..self.line_end(vl.start)];
            let tint = line_tint(line_full, vl.in_code);
            draw_tinted_segment(&mut p, fonts, seg, text_x, y_base, size, tint, vl.in_code);

            // Caret bar
            if focused && vi == caret_vl {
                let off = self.caret.clamp(vl.start, vl.end) - vl.start;
                let cx = text_x + measure_mono(fonts, &seg[..off], size);
                p.rect(Area::new(cx, y_top + 2.0, 1.8, lh - 4.0), 0.5, ACCENT, 1.0);
            }
        }

        // Empty-document gentle placeholder
        if self.text.is_empty() {
            p.text_styled(Style::Italic, "Start writing Markdown…", text_x + 4.0, pane.y + pad_top + size * 1.05, size, DIM);
        }

        f.over(&p.pix, (pane.x * k).round() as i32, (pane.y * k).round() as i32);
    }

    /// Subtle bottom status strip (line, col, words, save state).
    pub fn draw_status(&self, f: &mut Frame, fonts: &Fonts, bar: Area, k: f32) {
        let mut p = Painter::new(bar, k, fonts);
        p.rect(bar, 0.0, BAR, 1.0);
        p.rect(Area::new(bar.x, bar.y, bar.w, 1.0), 0.0, EDGE, 1.0);
        let (ln, col) = self.line_col();
        let words = self.word_count();
        let left = format!("Ln {ln}, Col {col}  ·  {words} {}", if words == 1 { "word" } else { "words" });
        let y = bar.y + bar.h / 2.0 + 4.0;
        p.text(&left, bar.x + 14.0, y, 11.5, DIM);

        let just_saved = !self.dirty && self.saved_at.is_some_and(|t| t.elapsed() < Duration::from_secs(3));
        let (right, rcol) = if self.dirty {
            ("Unsaved  ·  Ctrl+S to save", ACCENT)
        } else if just_saved {
            ("Saved", OK)
        } else {
            ("Ctrl+B bold  ·  Ctrl+I italic  ·  Ctrl+K code", [0x78, 0x7a, 0x82])
        };
        let rw = fonts.width(right, 11.5);
        if bar.w > fonts.width(&left, 11.5) + rw + 40.0 {
            p.text(right, bar.x + bar.w - rw - 14.0, y, 11.5, rcol);
        }
        f.over(&p.pix, (bar.x * k).round() as i32, (bar.y * k).round() as i32);
    }
}

fn measure_mono(fonts: &Fonts, s: &str, size: f32) -> f32 {
    let sp = fonts.char_width(Style::Mono, ' ', size);
    s.chars().map(|c| if c == '\t' { sp * 2.0 } else { fonts.char_width(Style::Mono, c, size) }).sum()
}

fn line_tint(line: &str, in_code: bool) -> Rgb {
    if in_code {
        return CODE_TINT;
    }
    let t = line.trim_start();
    if t.starts_with('#') {
        ACCENT
    } else if t.starts_with("$$") {
        MATH_TINT
    } else if t.starts_with('>') {
        QUOTE_TINT
    } else if t == "---" || t == "***" || t == "___" {
        DIM
    } else {
        TEXT
    }
}

/// Lightweight inline tinting for `code`, **bold**, and [links](url) inside a single monospace segment.
fn draw_tinted_segment(p: &mut Painter, fonts: &Fonts, seg: &str, mut x: f32, y: f32, size: f32, base: Rgb, in_code: bool) {
    let sp = fonts.char_width(Style::Mono, ' ', size);
    let draw_chunk = |p: &mut Painter, s: &str, x: &mut f32, col: Rgb| {
        for ch in s.chars() {
            if ch == '\t' {
                *x += sp * 2.0;
            } else {
                let mut buf = [0u8; 4];
                let st = ch.encode_utf8(&mut buf);
                *x = p.text_styled(Style::Mono, st, *x, y, size, col);
            }
        }
    };

    if in_code || base == ACCENT {
        draw_chunk(p, seg, &mut x, base);
        return;
    }

    let bytes = seg.as_bytes();
    let mut i = 0;
    // Tint leading list marker (- , * , 1. , - [x] )
    let ws = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
    if ws < bytes.len() {
        let rest = &seg[ws..];
        let marker_len = if rest.starts_with("- [ ] ") || rest.starts_with("- [x] ") || rest.starts_with("- [X] ") {
            6
        } else if rest.starts_with("- ") || rest.starts_with("* ") || rest.starts_with("+ ") || rest.starts_with("> ") {
            2
        } else {
            let d = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if d > 0 && rest.len() > d + 1 && rest.as_bytes()[d] == b'.' && rest.as_bytes()[d + 1] == b' ' {
                d + 2
            } else {
                0
            }
        };
        if marker_len > 0 {
            draw_chunk(p, &seg[..ws + marker_len], &mut x, MARKER_TINT);
            i = ws + marker_len;
        }
    }

    while i < bytes.len() {
        // Inline `code`
        if bytes[i] == b'`' {
            if let Some(rel) = seg[i + 1..].find('`') {
                draw_chunk(p, &seg[i..i + 2 + rel], &mut x, CODE_TINT);
                i += 2 + rel;
                continue;
            }
        }
        // Inline $math$ or $$math$$ (skip currency like "$5 and $10")
        if bytes[i] == b'$' && (i == 0 || bytes[i - 1] != b'\\') {
            if i + 1 < bytes.len() && bytes[i + 1] == b'$' {
                if let Some(rel) = seg[i + 2..].find("$$") {
                    draw_chunk(p, &seg[i..i + 4 + rel], &mut x, MATH_TINT);
                    i += 4 + rel;
                    continue;
                }
            } else if i + 1 < bytes.len() && !bytes[i + 1].is_ascii_whitespace() {
                if let Some(rel) = seg[i + 1..].find('$') {
                    let close = i + 1 + rel;
                    let before_ok = rel > 0 && !bytes[close - 1].is_ascii_whitespace() && bytes[close - 1] != b'\\';
                    let after_ok = close + 1 >= bytes.len() || !bytes[close + 1].is_ascii_digit();
                    if before_ok && after_ok {
                        draw_chunk(p, &seg[i..close + 1], &mut x, MATH_TINT);
                        i = close + 1;
                        continue;
                    }
                }
            }
        }
        // Inline [label](url)
        if bytes[i] == b'[' {
            if let Some(cb) = seg[i + 1..].find("](") {
                let after = i + 1 + cb + 2;
                if let Some(cp) = seg[after..].find(')') {
                    draw_chunk(p, &seg[i..i + 1 + cb + 1], &mut x, LINK_TINT);
                    draw_chunk(p, &seg[i + 1 + cb + 1..after + cp + 1], &mut x, DIM);
                    i = after + cp + 1;
                    continue;
                }
            }
        }
        // Inline **bold**
        if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(rel) = seg[i + 2..].find("**") {
                draw_chunk(p, &seg[i..i + 4 + rel], &mut x, [0xf6, 0xe8, 0xd4]);
                i += 4 + rel;
                continue;
            }
        }
        let ch = seg[i..].chars().next().unwrap();
        draw_chunk(p, &seg[i..i + ch.len_utf8()], &mut x, base);
        i += ch.len_utf8();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_undo_redo_and_formatting() {
        let mut ed = Editor::new("hello world".into());
        ed.anchor = 6;
        ed.caret = 11;
        ed.wrap_selection("**");
        assert_eq!(ed.text, "hello **world**");
        // Wrap again unwraps cleanly
        ed.wrap_selection("**");
        assert_eq!(ed.text, "hello world");
        assert!(ed.undo());
        assert_eq!(ed.text, "hello **world**");
        assert!(ed.redo());
        assert_eq!(ed.text, "hello world");
    }

    #[test]
    fn smart_list_continuation_and_clear() {
        let mut ed = Editor::new("- [ ] task one".into());
        ed.caret = ed.text.len();
        ed.anchor = ed.caret;
        ed.newline();
        assert_eq!(ed.text, "- [ ] task one\n- [ ] ");
        // Pressing Enter on empty task clears prefix
        ed.newline();
        assert_eq!(ed.text, "- [ ] task one\n");
    }
}
