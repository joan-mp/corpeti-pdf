//! Markdown parser, outline extractor, and calm dark-theme reader layout/renderer.

use crate::math::{self, MacroEnv, MathBox};
use crate::paint::{Area, Fonts, Frame, Painter, Rgb, Style, ACCENT, CANVAS, CODE_BG, DIM, EDGE, OK, TEXT};

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub math: bool,
    pub strike: bool,
    pub link: Option<String>,
}

impl Span {
    fn plain(text: impl Into<String>) -> Self {
        Span { text: text.into(), bold: false, italic: false, code: false, math: false, strike: false, link: None }
    }

    fn style(&self) -> Style {
        if self.code {
            Style::Mono
        } else if self.bold {
            Style::Bold
        } else if self.italic {
            Style::Italic
        } else {
            Style::Regular
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ListKind {
    Bullet,
    Ordered(usize),
    Task { checked: bool, line_idx: usize },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Heading { level: u8, spans: Vec<Span>, plain: String, slug: String, line_idx: usize },
    Paragraph { spans: Vec<Span>, line_idx: usize },
    CodeBlock { lang: String, code: String, line_idx: usize },
    MathBlock { tex: String, line_idx: usize },
    Quote { blocks: Vec<Block>, line_idx: usize },
    ListItem { indent: usize, kind: ListKind, spans: Vec<Span>, line_idx: usize },
    Table { headers: Vec<Vec<Span>>, aligns: Vec<Align>, rows: Vec<Vec<Vec<Span>>>, line_idx: usize },
    Rule { line_idx: usize },
}

pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

fn plain_text(spans: &[Span]) -> String {
    let mut out = String::new();
    for s in spans {
        out.push_str(&s.text);
    }
    out
}

pub fn parse(src: &str) -> Vec<Block> {
    let lines: Vec<&str> = src.lines().collect();
    parse_lines(&lines, 0)
}

fn parse_lines(lines: &[&str], base_line: usize) -> Vec<Block> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block ``` or ~~~ (```math / ```latex renders as display math)
        if let Some((fence_ch, fence_len, lang)) = parse_fence_open(trimmed) {
            let start_line = base_line + i;
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if t.len() >= fence_len && t.chars().all(|c| c == fence_ch) {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            if matches!(lang.to_ascii_lowercase().as_str(), "math" | "latex" | "tex") {
                out.push(Block::MathBlock { tex: code_lines.join("\n"), line_idx: start_line });
            } else {
                out.push(Block::CodeBlock { lang, code: code_lines.join("\n"), line_idx: start_line });
            }
            continue;
        }

        // Display math block $$ ... $$ (single-line or multi-line)
        if let Some(after) = trimmed.strip_prefix("$$") {
            let start_line = base_line + i;
            if let Some(single) = after.strip_suffix("$$").filter(|_| !after.is_empty()) {
                out.push(Block::MathBlock { tex: single.trim().to_string(), line_idx: start_line });
                i += 1;
                continue;
            }
            let mut tex_lines = Vec::new();
            if !after.trim().is_empty() {
                tex_lines.push(after.trim());
            }
            i += 1;
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(before) = t.strip_suffix("$$") {
                    if !before.trim().is_empty() {
                        tex_lines.push(before.trim());
                    }
                    i += 1;
                    break;
                }
                tex_lines.push(lines[i]);
                i += 1;
            }
            out.push(Block::MathBlock { tex: tex_lines.join("\n"), line_idx: start_line });
            continue;
        }

        // ATX Heading
        if let Some((level, rest)) = parse_atx_heading(trimmed) {
            let spans = parse_inlines(rest);
            let plain = plain_text(&spans);
            let slug = slugify(&plain);
            out.push(Block::Heading { level, spans, plain, slug, line_idx: base_line + i });
            i += 1;
            continue;
        }

        // Horizontal rule
        if is_rule(trimmed) {
            out.push(Block::Rule { line_idx: base_line + i });
            i += 1;
            continue;
        }

        // Blockquote
        if trimmed.starts_with('>') {
            let start_line = base_line + i;
            let mut q_lines = Vec::new();
            while i < lines.len() {
                let lt = lines[i].trim_start();
                if let Some(after) = lt.strip_prefix('>') {
                    q_lines.push(after.strip_prefix(' ').unwrap_or(after));
                    i += 1;
                } else {
                    break;
                }
            }
            let inner = parse_lines(&q_lines, start_line);
            out.push(Block::Quote { blocks: inner, line_idx: start_line });
            continue;
        }

        // GFM Table (header row + separator row)
        if i + 1 < lines.len() && raw.contains('|') {
            if let Some(aligns) = parse_table_sep(lines[i + 1]) {
                let start_line = base_line + i;
                let header_cells = split_table_row(raw);
                if header_cells.len() == aligns.len() && !aligns.is_empty() {
                    let headers: Vec<Vec<Span>> = header_cells.into_iter().map(|c| parse_inlines(&c)).collect();
                    i += 2;
                    let mut rows = Vec::new();
                    while i < lines.len() {
                        let r = lines[i].trim();
                        if r.is_empty() || !r.contains('|') {
                            break;
                        }
                        let mut cells = split_table_row(r);
                        cells.resize(aligns.len(), String::new());
                        rows.push(cells.into_iter().map(|c| parse_inlines(&c)).collect());
                        i += 1;
                    }
                    out.push(Block::Table { headers, aligns, rows, line_idx: start_line });
                    continue;
                }
            }
        }

        // List item (-, *, +, or 1.)
        if let Some((indent, kind, rest)) = parse_list_item(raw, base_line + i) {
            let start_line = base_line + i;
            let mut text = rest.to_string();
            i += 1;
            // Continuation indented lines
            while i < lines.len() {
                let next = lines[i];
                let nt = next.trim();
                if nt.is_empty()
                    || parse_fence_open(nt).is_some()
                    || parse_atx_heading(nt).is_some()
                    || is_rule(nt)
                    || nt.starts_with('>')
                    || parse_list_item(next, base_line + i).is_some()
                {
                    break;
                }
                let leading_spaces = next.chars().take_while(|&c| c == ' ' || c == '\t').count();
                if leading_spaces >= 2 {
                    text.push(' ');
                    text.push_str(nt);
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(Block::ListItem { indent, kind, spans: parse_inlines(&text), line_idx: start_line });
            continue;
        }

        // Setext heading (next line is === or ---)
        if i + 1 < lines.len() {
            let next_t = lines[i + 1].trim();
            if !next_t.is_empty() && next_t.len() >= 3 && (next_t.chars().all(|c| c == '=') || next_t.chars().all(|c| c == '-')) {
                let level = if next_t.starts_with('=') { 1 } else { 2 };
                let spans = parse_inlines(trimmed);
                let plain = plain_text(&spans);
                let slug = slugify(&plain);
                out.push(Block::Heading { level, spans, plain, slug, line_idx: base_line + i });
                i += 2;
                continue;
            }
        }

        // Paragraph
        let start_line = base_line + i;
        let mut para = Vec::new();
        while i < lines.len() {
            let l = lines[i];
            let lt = l.trim();
            if lt.is_empty() {
                break;
            }
            if !para.is_empty()
                && (parse_fence_open(lt).is_some()
                    || lt.starts_with("$$")
                    || parse_atx_heading(lt).is_some()
                    || is_rule(lt)
                    || lt.starts_with('>')
                    || parse_list_item(l, base_line + i).is_some())
            {
                break;
            }
            // Check if next line makes this a Setext heading
            if !para.is_empty() && i + 1 < lines.len() {
                let nt = lines[i + 1].trim();
                if nt.len() >= 3 && (nt.chars().all(|c| c == '=') || nt.chars().all(|c| c == '-')) {
                    break;
                }
            }
            para.push(lt);
            i += 1;
        }
        if !para.is_empty() {
            let joined = para.join(" ");
            out.push(Block::Paragraph { spans: parse_inlines(&joined), line_idx: start_line });
        }
    }
    out
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, String)> {
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|&c| c == ch).count();
    if len < 3 {
        return None;
    }
    let rest = trimmed[len..].trim();
    if ch == '`' && rest.contains('`') {
        return None;
    }
    Some((ch, len, rest.split_whitespace().next().unwrap_or("").to_string()))
}

fn parse_atx_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim_end();
    Some((hashes as u8, text))
}

fn is_rule(trimmed: &str) -> bool {
    let no_sp: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if no_sp.len() < 3 {
        return false;
    }
    let ch = no_sp.chars().next().unwrap();
    matches!(ch, '-' | '*' | '_') && no_sp.chars().all(|c| c == ch)
}

fn parse_list_item(raw: &str, line_idx: usize) -> Option<(usize, ListKind, &str)> {
    let mut spaces = 0usize;
    let mut byte_pos = 0usize;
    for (idx, c) in raw.char_indices() {
        match c {
            ' ' => spaces += 1,
            '\t' => spaces += 2,
            _ => {
                byte_pos = idx;
                break;
            }
        }
        byte_pos = idx + c.len_utf8();
    }
    let s = &raw[byte_pos..];
    let indent = spaces / 2;

    // Unordered: -, *, + followed by space
    if let Some(first) = s.chars().next() {
        if matches!(first, '-' | '*' | '+') {
            if let Some(after) = s[1..].strip_prefix(' ').or_else(|| s[1..].strip_prefix('\t')) {
                // Task list checkbox: [ ] or [x] or [X]
                if after.len() >= 3 && after.starts_with('[') && after.as_bytes()[2] == b']' {
                    let mid = after.as_bytes()[1];
                    if matches!(mid, b' ' | b'x' | b'X') && (after.len() == 3 || after.as_bytes()[3] == b' ') {
                        let rest = after.get(4..).unwrap_or("").trim_start();
                        return Some((indent, ListKind::Task { checked: mid != b' ', line_idx }, rest));
                    }
                }
                return Some((indent, ListKind::Bullet, after.trim_start()));
            }
        }
    }

    // Ordered: digits + '.' or ')' + space
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 6 && s.len() > digits + 1 {
        let sep = s.as_bytes()[digits];
        let sp = s.as_bytes()[digits + 1];
        if (sep == b'.' || sep == b')') && (sp == b' ' || sp == b'\t') {
            if let Ok(n) = s[..digits].parse::<usize>() {
                return Some((indent, ListKind::Ordered(n), s[digits + 2..].trim_start()));
            }
        }
    }
    None
}

fn split_table_row(line: &str) -> Vec<String> {
    let mut s = line.trim();
    if let Some(rest) = s.strip_prefix('|') {
        s = rest;
    }
    if let Some(rest) = s.strip_suffix('|') {
        s = rest;
    }
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            if ch != '|' {
                cur.push('\\');
            }
            cur.push(ch);
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '|' {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if esc {
        cur.push('\\');
    }
    cells.push(cur.trim().to_string());
    cells
}

fn parse_table_sep(line: &str) -> Option<Vec<Align>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') && !trimmed.contains('-') {
        return None;
    }
    let cells = split_table_row(trimmed);
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for c in cells {
        if c.is_empty() {
            return None;
        }
        let left = c.starts_with(':');
        let right = c.ends_with(':');
        let inner = c.trim_start_matches(':').trim_end_matches(':');
        if inner.len() < 2 || !inner.chars().all(|ch| ch == '-') {
            return None;
        }
        aligns.push(match (left, right) {
            (true, true) => Align::Center,
            (false, true) => Align::Right,
            _ => Align::Left,
        });
    }
    Some(aligns)
}

pub fn parse_inlines(s: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut buf = String::new();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    let flush = |out: &mut Vec<Span>, buf: &mut String| {
        if !buf.is_empty() {
            out.push(Span::plain(std::mem::take(buf)));
        }
    };

    while i < len {
        let b = bytes[i];
        // Backslash escape
        if b == b'\\' && i + 1 < len && bytes[i + 1].is_ascii_punctuation() {
            buf.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        // Inline code: `...` or ``...``
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            let delim = &s[i..i + ticks];
            if let Some(end_rel) = s[i + ticks..].find(delim) {
                flush(&mut out, &mut buf);
                let inner = &s[i + ticks..i + ticks + end_rel];
                let inner = inner.strip_prefix(' ').and_then(|x| x.strip_suffix(' ')).unwrap_or(inner);
                out.push(Span { text: inner.to_string(), code: true, ..Span::plain("") });
                i = i + ticks + end_rel + ticks;
                continue;
            }
        }
        // Inline math: $$...$$ or $...$ (avoid currency like "$5 and $10")
        if b == b'$' {
            if i + 1 < len && bytes[i + 1] == b'$' {
                if let Some(end_rel) = s[i + 2..].find("$$") {
                    let inner = s[i + 2..i + 2 + end_rel].trim();
                    if !inner.is_empty() {
                        flush(&mut out, &mut buf);
                        out.push(Span { text: inner.to_string(), math: true, ..Span::plain("") });
                        i = i + 4 + end_rel;
                        continue;
                    }
                }
            } else if i + 1 < len && !bytes[i + 1].is_ascii_whitespace() {
                if let Some(end_rel) = find_closing_math(&s[i + 1..]) {
                    let inner = &s[i + 1..i + 1 + end_rel];
                    let after_pos = i + 2 + end_rel;
                    let after_is_digit = after_pos < len && bytes[after_pos].is_ascii_digit();
                    if !inner.is_empty() && !after_is_digit {
                        flush(&mut out, &mut buf);
                        out.push(Span { text: inner.to_string(), math: true, ..Span::plain("") });
                        i = after_pos;
                        continue;
                    }
                }
            }
        }
        // Image ![alt](url) -> graceful inline badge
        if b == b'!' && i + 1 < len && bytes[i + 1] == b'[' {
            if let Some((label, url, next_i)) = parse_bracket_link(s, i + 1) {
                flush(&mut out, &mut buf);
                let desc = if label.is_empty() { url.to_string() } else { label.to_string() };
                out.push(Span { text: format!("[img: {desc}]"), italic: true, link: Some(url.to_string()), ..Span::plain("") });
                i = next_i;
                continue;
            }
        }
        // Link [label](url)
        if b == b'[' {
            if let Some((label, url, next_i)) = parse_bracket_link(s, i) {
                flush(&mut out, &mut buf);
                let mut inner = parse_inlines(label);
                for sp in &mut inner {
                    sp.link = Some(url.to_string());
                }
                if inner.is_empty() {
                    out.push(Span { text: url.to_string(), link: Some(url.to_string()), ..Span::plain("") });
                } else {
                    out.extend(inner);
                }
                i = next_i;
                continue;
            }
        }
        // Autolink <https://...>
        if b == b'<' {
            if let Some(end_rel) = s[i + 1..].find('>') {
                let inside = &s[i + 1..i + 1 + end_rel];
                if (inside.starts_with("http://") || inside.starts_with("https://") || inside.starts_with("mailto:")) && !inside.contains(' ') {
                    flush(&mut out, &mut buf);
                    out.push(Span { text: inside.to_string(), link: Some(inside.to_string()), ..Span::plain("") });
                    i = i + 2 + end_rel;
                    continue;
                }
            }
        }
        // Strikethrough ~~...~~
        if b == b'~' && i + 1 < len && bytes[i + 1] == b'~' {
            if let Some(end_rel) = s[i + 2..].find("~~") {
                if end_rel > 0 {
                    flush(&mut out, &mut buf);
                    let mut inner = parse_inlines(&s[i + 2..i + 2 + end_rel]);
                    for sp in &mut inner {
                        sp.strike = true;
                    }
                    out.extend(inner);
                    i = i + 4 + end_rel;
                    continue;
                }
            }
        }
        // Bold + Italic ***...*** or ___...___
        if (b == b'*' || b == b'_') && i + 2 < len && bytes[i + 1] == b && bytes[i + 2] == b {
            let delim = if b == b'*' { "***" } else { "___" };
            if let Some(end_rel) = s[i + 3..].find(delim) {
                if end_rel > 0 {
                    flush(&mut out, &mut buf);
                    let mut inner = parse_inlines(&s[i + 3..i + 3 + end_rel]);
                    for sp in &mut inner {
                        sp.bold = true;
                        sp.italic = true;
                    }
                    out.extend(inner);
                    i = i + 6 + end_rel;
                    continue;
                }
            }
        }
        // Bold **...** or __...__
        if (b == b'*' || b == b'_') && i + 1 < len && bytes[i + 1] == b {
            let delim = if b == b'*' { "**" } else { "__" };
            if let Some(end_rel) = s[i + 2..].find(delim) {
                if end_rel > 0 {
                    flush(&mut out, &mut buf);
                    let mut inner = parse_inlines(&s[i + 2..i + 2 + end_rel]);
                    for sp in &mut inner {
                        sp.bold = true;
                    }
                    out.extend(inner);
                    i = i + 4 + end_rel;
                    continue;
                }
            }
        }
        // Italic *...* or _..._ (avoid snake_case mid-word underscores)
        if b == b'*' || (b == b'_' && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())) {
            let ch = b as char;
            if let Some(end_rel) = find_closing_single(&s[i + 1..], ch) {
                if end_rel > 0 {
                    flush(&mut out, &mut buf);
                    let mut inner = parse_inlines(&s[i + 1..i + 1 + end_rel]);
                    for sp in &mut inner {
                        sp.italic = true;
                    }
                    out.extend(inner);
                    i = i + 2 + end_rel;
                    continue;
                }
            }
        }

        let ch = s[i..].chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    flush(&mut out, &mut buf);
    out
}

fn find_closing_math(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'$' {
            // Closing $ must not be preceded by whitespace and not be $$
            let doubled = i + 1 < bytes.len() && bytes[i + 1] == b'$';
            if !doubled && i > 0 && !bytes[i - 1].is_ascii_whitespace() {
                return Some(i);
            }
            return None;
        }
        i += 1;
    }
    None
}

fn find_closing_single(s: &str, delim: char) -> Option<usize> {
    let bytes = s.as_bytes();
    let d = delim as u8;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == d {
            // Don't close inside ** or mid-word _
            let doubled = i + 1 < bytes.len() && bytes[i + 1] == d;
            let mid_word = d == b'_' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphanumeric();
            if !doubled && !mid_word && i > 0 && bytes[i - 1] != b' ' {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn parse_bracket_link(s: &str, open_bracket: usize) -> Option<(&str, &str, usize)> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = open_bracket;
    let mut close_bracket = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'[' => depth += 1,
            b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close_bracket = Some(i);
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let cb = close_bracket?;
    if cb + 1 >= bytes.len() || bytes[cb + 1] != b'(' {
        return None;
    }
    let mut pdepth = 0usize;
    let mut j = cb + 1;
    let mut close_paren = None;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 1,
            b'(' => pdepth += 1,
            b')' => {
                pdepth = pdepth.saturating_sub(1);
                if pdepth == 0 {
                    close_paren = Some(j);
                    break;
                }
            }
            _ => {}
        }
        j += 1;
    }
    let cp = close_paren?;
    let label = &s[open_bracket + 1..cb];
    let raw_url = s[cb + 2..cp].trim();
    // Strip optional title after space: (url "title")
    let url = raw_url.split_whitespace().next().unwrap_or(raw_url);
    let url = url.strip_prefix('<').and_then(|u| u.strip_suffix('>')).unwrap_or(url);
    Some((label, url, cp + 1))
}

/// Toggle `- [ ]` <-> `- [x]` on `line_idx` in Markdown source. Returns true if changed.
pub fn toggle_task_line(src: &mut String, line_idx: usize) -> bool {
    let mut cur = 0usize;
    let mut pos = 0usize;
    for line in src.split_inclusive('\n') {
        if cur == line_idx {
            if let Some(rel) = line.find("[ ]") {
                let abs = pos + rel + 1;
                src.replace_range(abs..abs + 1, "x");
                return true;
            }
            if let Some(rel) = line.find("[x]").or_else(|| line.find("[X]")) {
                let abs = pos + rel + 1;
                src.replace_range(abs..abs + 1, " ");
                return true;
            }
            return false;
        }
        pos += line.len();
        cur += 1;
    }
    false
}

// ---------------------------------------------------------------------------
// Laid-out Markdown Document for fast viewport-culled rendering & interaction
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct HeadingEntry {
    pub slug: String,
    pub y: f32,
}

#[derive(Clone, Debug)]
pub struct LinkHit {
    pub rect: Area,
    pub target: String,
}

#[derive(Clone, Debug)]
pub struct CheckHit {
    pub rect: Area,
    pub line_idx: usize,
}

#[derive(Clone, Debug)]
struct TextRun {
    x: f32,
    y_base: f32,
    w: f32,
    h: f32,
    size: f32,
    style: Style,
    color: Rgb,
    text: String,
    code_bg: bool,
    strike: bool,
    underline: bool,
    char_start: usize,
}

#[derive(Clone, Debug)]
enum DrawCmd {
    Rect { area: Area, radius: f32, color: Rgb, alpha: f32 },
    StrokeRect { area: Area, radius: f32, width: f32, color: Rgb, alpha: f32 },
    Check { area: Area, color: Rgb },
    Run(TextRun),
    Math { x: f32, y_base: f32, color: Rgb, box_: MathBox, char_start: usize, char_len: usize },
}

impl DrawCmd {
    fn y_bounds(&self) -> (f32, f32) {
        match self {
            DrawCmd::Rect { area, .. } | DrawCmd::StrokeRect { area, .. } | DrawCmd::Check { area, .. } => (area.y, area.y + area.h),
            DrawCmd::Run(r) => (r.y_base - r.h, r.y_base + r.h * 0.35),
            DrawCmd::Math { y_base, box_, .. } => (y_base - box_.ascent - 4.0, y_base + box_.descent + 4.0),
        }
    }
}

#[derive(Clone, Debug)]
pub struct FindHit {
    pub start: usize,
    pub end: usize,
    pub y: f32,
}

pub struct MdLayout {
    pub width: f32,
    pub zoom: f32,
    pub total_h: f32,
    pub headings: Vec<HeadingEntry>,
    pub links: Vec<LinkHit>,
    pub checks: Vec<CheckHit>,
    /// Concatenated plain text of visible runs for selection, copy, and search.
    pub plain: String,
    cmds: Vec<DrawCmd>,
    /// Strictly monotonic `(source_line_frac, preview_y)` anchors for O(log N) bidirectional split scroll sync.
    pub anchors: Vec<(f32, f32)>,
}

const HEADING_INK: Rgb = [0xf5, 0xf3, 0xee];
const BODY_INK: Rgb = TEXT;
const QUOTE_INK: Rgb = [0xc9, 0xc7, 0xc0];
const CODE_INK: Rgb = [0xdc, 0xe4, 0xf0];
const RULE_COL: Rgb = [0x34, 0x36, 0x3d];
const TABLE_HDR_BG: Rgb = [0x26, 0x28, 0x2e];
const TABLE_ALT_BG: Rgb = [0x20, 0x21, 0x26];
const INLINE_CODE_BG: Rgb = [0x2b, 0x2d, 0x35];

impl MdLayout {
    pub fn build(blocks: &[Block], fonts: &Fonts, pane_w: f32, zoom: f32, total_lines: usize) -> Self {
        let zoom = zoom.clamp(0.6, 2.5);
        let pad_x = (pane_w * 0.06).clamp(20.0, 48.0);
        let col_w = (pane_w - pad_x * 2.0).clamp(180.0, 740.0 * zoom.sqrt());
        let x0 = ((pane_w - col_w) / 2.0).max(pad_x);
        let top_pad = 28.0 * zoom;

        let mut b = Builder {
            fonts,
            zoom,
            y: top_pad,
            headings: Vec::new(),
            links: Vec::new(),
            checks: Vec::new(),
            plain: String::new(),
            cmds: Vec::new(),
            line_y: Vec::new(),
            macros: MacroEnv::default(),
        };
        b.layout_blocks(blocks, x0, col_w, false);
        let content_end_y = (b.y - top_pad).max(0.0);
        b.y += 48.0 * zoom;

        // Build strictly monotonic (line_frac, preview_scroll_y) anchors for sub-ms bidirectional sync.
        let mut anchors: Vec<(f32, f32)> = Vec::with_capacity(b.line_y.len() + 2);
        anchors.push((0.0, 0.0));
        for &(ln, y) in &b.line_y {
            let lf = ln as f32;
            let sy = (y - top_pad).max(0.0);
            let last = *anchors.last().unwrap();
            if lf > last.0 + 1e-3 && sy > last.1 + 1e-3 {
                anchors.push((lf, sy));
            }
        }
        let end_l = (total_lines.max(1) as f32).max(anchors.last().unwrap().0 + 1.0);
        let end_y = content_end_y.max(anchors.last().unwrap().1 + 1.0);
        anchors.push((end_l, end_y));

        MdLayout {
            width: pane_w,
            zoom,
            total_h: b.y,
            headings: b.headings,
            links: b.links,
            checks: b.checks,
            plain: b.plain,
            cmds: b.cmds,
            anchors,
        }
    }

    pub fn link_at(&self, x: f32, doc_y: f32) -> Option<&str> {
        self.links.iter().find(|l| l.rect.has(x, doc_y)).map(|l| l.target.as_str())
    }

    pub fn check_at(&self, x: f32, doc_y: f32) -> Option<usize> {
        self.checks.iter().find(|c| c.rect.has(x, doc_y)).map(|c| c.line_idx)
    }

    /// Nearest character offset in `self.plain` to `(x, doc_y)`.
    pub fn char_at(&self, fonts: &Fonts, x: f32, doc_y: f32) -> Option<usize> {
        let mut best: Option<(f32, usize)> = None;
        for cmd in &self.cmds {
            let DrawCmd::Run(r) = cmd else { continue };
            let top = r.y_base - r.size * 0.85;
            let bot = r.y_base + r.size * 0.30;
            let dy = if doc_y < top { top - doc_y } else if doc_y > bot { doc_y - bot } else { 0.0 };
            let dx = if x < r.x { r.x - x } else if x > r.x + r.w { x - (r.x + r.w) } else { 0.0 };
            let dist = dy * 4.0 + dx;
            if best.is_none_or(|(bd, _)| dist < bd) {
                let mut cx = r.x;
                let mut off = r.char_start;
                for ch in r.text.chars() {
                    let cw = fonts.char_width(r.style, ch, r.size);
                    if x < cx + cw * 0.5 {
                        break;
                    }
                    cx += cw;
                    off += ch.len_utf8();
                }
                best = Some((dist, off));
            }
        }
        best.map(|(_, o)| o)
    }

    /// Find case-insensitive matches in `self.plain`.
    pub fn find(&self, query: &str) -> Vec<FindHit> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        // Build lowercase char-mapped search
        let hay_chars: Vec<(usize, char)> = self.plain.char_indices().collect();
        let hay_lc: Vec<char> = hay_chars.iter().flat_map(|(_, c)| c.to_lowercase()).collect();
        let hay_bytes: Vec<usize> = hay_chars
            .iter()
            .flat_map(|&(b, c)| std::iter::repeat_n(b, c.to_lowercase().count()))
            .collect();
        let needle: Vec<char> = q.chars().collect();
        if needle.is_empty() || needle.len() > hay_lc.len() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        let mut i = 0;
        while i + needle.len() <= hay_lc.len() {
            if hay_lc[i..i + needle.len()] == needle[..] {
                let start = hay_bytes[i];
                let end_idx = i + needle.len();
                let end = if end_idx < hay_bytes.len() { hay_bytes[end_idx] } else { self.plain.len() };
                let y = self.y_for_byte(start);
                hits.push(FindHit { start, end, y });
                i += needle.len();
            } else {
                i += 1;
            }
        }
        hits
    }

    fn y_for_byte(&self, byte_off: usize) -> f32 {
        for cmd in &self.cmds {
            match cmd {
                DrawCmd::Run(r) if byte_off >= r.char_start && byte_off <= r.char_start + r.text.len() => {
                    return (r.y_base - r.size).max(0.0);
                }
                DrawCmd::Math { y_base, box_, char_start, char_len, .. } if byte_off >= *char_start && byte_off <= *char_start + *char_len => {
                    return (y_base - box_.ascent).max(0.0);
                }
                _ => {}
            }
        }
        0.0
    }

    pub fn y_for_line(&self, line_idx: usize) -> f32 {
        self.line_to_y(line_idx as f32)
    }

    /// O(log N) piecewise-linear mapping from fractional source line -> preview scroll Y.
    pub fn line_to_y(&self, line_frac: f32) -> f32 {
        let a = &self.anchors;
        if a.len() < 2 || line_frac <= a[0].0 {
            return 0.0;
        }
        let last = a.len() - 1;
        if line_frac >= a[last].0 {
            return a[last].1;
        }
        let i = a.partition_point(|&(l, _)| l <= line_frac).clamp(1, last);
        let (l0, y0) = a[i - 1];
        let (l1, y1) = a[i];
        let t = ((line_frac - l0) / (l1 - l0).max(1e-6)).clamp(0.0, 1.0);
        y0 + (y1 - y0) * t
    }

    /// O(log N) inverse mapping from preview scroll Y -> fractional source line.
    pub fn y_to_line(&self, y: f32) -> f32 {
        let a = &self.anchors;
        if a.len() < 2 || y <= a[0].1 {
            return 0.0;
        }
        let last = a.len() - 1;
        if y >= a[last].1 {
            return a[last].0;
        }
        let i = a.partition_point(|&(_, ay)| ay <= y).clamp(1, last);
        let (l0, y0) = a[i - 1];
        let (l1, y1) = a[i];
        let t = ((y - y0) / (y1 - y0).max(1e-6)).clamp(0.0, 1.0);
        l0 + (l1 - l0) * t
    }

    /// Paint the visible region of the Markdown document into `frame` inside `pane` (logical coords).
    pub fn draw(
        &self,
        f: &mut Frame,
        fonts: &Fonts,
        pane: Area,
        k: f32,
        scroll_y: f32,
        selection: Option<(usize, usize)>,
        find_hits: &[FindHit],
        active_hit: Option<usize>,
    ) {
        if pane.w < 4.0 || pane.h < 4.0 {
            return;
        }
        let mut p = Painter::new(pane, k, fonts);
        p.rect(pane, 0.0, CANVAS, 1.0);

        let vis_top = scroll_y - 40.0;
        let vis_bot = scroll_y + pane.h + 40.0;
        let sel = selection.map(|(a, b)| (a.min(b), a.max(b))).filter(|(a, b)| a < b);

        // Pass 1: Draw shapes and text
        for cmd in &self.cmds {
            let (y0, y1) = cmd.y_bounds();
            if y1 < vis_top || y0 > vis_bot {
                continue;
            }
            match cmd {
                DrawCmd::Rect { area, radius, color, alpha } => {
                    let a = Area::new(pane.x + area.x, pane.y + area.y - scroll_y, area.w, area.h);
                    p.rect(a, *radius, *color, *alpha);
                }
                DrawCmd::StrokeRect { area, radius, width, color, alpha } => {
                    let a = Area::new(pane.x + area.x, pane.y + area.y - scroll_y, area.w, area.h);
                    p.stroke_rect(a, *radius, *width, *color, *alpha);
                }
                DrawCmd::Check { area, color } => {
                    let a = Area::new(pane.x + area.x, pane.y + area.y - scroll_y, area.w, area.h);
                    p.check(a, *color);
                }
                DrawCmd::Math { x, y_base, color, box_, char_start, char_len } => {
                    let sx = pane.x + *x;
                    let sy = pane.y + *y_base - scroll_y;
                    let r_end = *char_start + *char_len;
                    if let Some((sa, sb)) = sel {
                        if sb > *char_start && sa < r_end {
                            p.rect(Area::new(sx - 2.0, sy - box_.ascent, box_.w + 4.0, box_.ascent + box_.descent), 3.0, [0x3b, 0x5c, 0x8a], 0.6);
                        }
                    }
                    for (hi_idx, hit) in find_hits.iter().enumerate() {
                        if hit.end > *char_start && hit.start < r_end {
                            let col = if active_hit == Some(hi_idx) { ACCENT } else { [0x6e, 0x5a, 0x24] };
                            p.rect(Area::new(sx - 2.0, sy - box_.ascent, box_.w + 4.0, box_.ascent + box_.descent), 3.0, col, 0.55);
                        }
                    }
                    box_.draw(&mut p, sx, sy, *color);
                }
                DrawCmd::Run(r) => {
                    let sx = pane.x + r.x;
                    let sy = pane.y + r.y_base - scroll_y;
                    let r_end = r.char_start + r.text.len();

                    // Selection highlight behind text
                    if let Some((sa, sb)) = sel {
                        if sb > r.char_start && sa < r_end {
                            let lo = sa.max(r.char_start) - r.char_start;
                            let hi = sb.min(r_end) - r.char_start;
                            if r.text.is_char_boundary(lo) && r.text.is_char_boundary(hi) {
                                let x_lo = sx + fonts.width_styled(r.style, &r.text[..lo], r.size);
                                let w_hi = fonts.width_styled(r.style, &r.text[lo..hi], r.size);
                                p.rect(Area::new(x_lo, sy - r.size * 0.85, w_hi, r.size * 1.15), 2.0, [0x3b, 0x5c, 0x8a], 0.85);
                            }
                        }
                    }

                    // Find hit highlights behind text
                    for (hi_idx, hit) in find_hits.iter().enumerate() {
                        if hit.end > r.char_start && hit.start < r_end {
                            let lo = hit.start.max(r.char_start) - r.char_start;
                            let hi = hit.end.min(r_end) - r.char_start;
                            if r.text.is_char_boundary(lo) && r.text.is_char_boundary(hi) {
                                let x_lo = sx + fonts.width_styled(r.style, &r.text[..lo], r.size);
                                let w_hi = fonts.width_styled(r.style, &r.text[lo..hi], r.size);
                                let col = if active_hit == Some(hi_idx) { ACCENT } else { [0x6e, 0x5a, 0x24] };
                                p.rect(Area::new(x_lo - 1.0, sy - r.size * 0.85, w_hi + 2.0, r.size * 1.15), 2.5, col, 0.75);
                            }
                        }
                    }

                    if r.code_bg {
                        p.rect(Area::new(sx - 3.5, sy - r.size * 0.84, r.w + 7.0, r.size * 1.16), 4.0, INLINE_CODE_BG, 1.0);
                    }
                    p.text_styled(r.style, &r.text, sx, sy, r.size, r.color);
                    if r.underline {
                        p.rect(Area::new(sx, sy + 2.0, r.w, 1.0), 0.0, r.color, 0.55);
                    }
                    if r.strike {
                        p.rect(Area::new(sx, sy - r.size * 0.30, r.w, 1.1), 0.0, r.color, 0.75);
                    }
                }
            }
        }

        f.over(&p.pix, (pane.x * k).round() as i32, (pane.y * k).round() as i32);
    }
}

struct Builder<'a> {
    fonts: &'a Fonts,
    zoom: f32,
    y: f32,
    headings: Vec<HeadingEntry>,
    links: Vec<LinkHit>,
    checks: Vec<CheckHit>,
    plain: String,
    cmds: Vec<DrawCmd>,
    line_y: Vec<(usize, f32)>,
    macros: MacroEnv,
}

impl Builder<'_> {
    fn base_size(&self) -> f32 {
        15.5 * self.zoom
    }

    fn note_line(&mut self, line_idx: usize) {
        self.line_y.push((line_idx, self.y));
    }

    fn layout_blocks(&mut self, blocks: &[Block], x0: f32, max_w: f32, in_quote: bool) {
        let sz = self.base_size();
        for (idx, blk) in blocks.iter().enumerate() {
            match blk {
                Block::Heading { level, spans, plain, slug, line_idx } => {
                    if idx > 0 {
                        self.y += match level {
                            1 => sz * 1.25,
                            2 => sz * 1.05,
                            _ => sz * 0.75,
                        };
                    }
                    self.note_line(*line_idx);
                    let _ = plain;
                    self.headings.push(HeadingEntry {
                        slug: slug.clone(),
                        y: (self.y - 12.0 * self.zoom).max(0.0),
                    });
                    let h_sz = sz
                        * match level {
                            1 => 1.95,
                            2 => 1.50,
                            3 => 1.24,
                            4 => 1.08,
                            _ => 0.98,
                        };
                    let ink = if *level <= 4 { HEADING_INK } else { DIM };
                    let bold_spans: Vec<Span> = spans.iter().map(|s| Span { bold: true, ..s.clone() }).collect();
                    self.layout_spans(&bold_spans, x0, max_w, h_sz, h_sz * 1.32, ink);
                    if *level <= 2 {
                        self.y += 4.0 * self.zoom;
                        self.cmds.push(DrawCmd::Rect {
                            area: Area::new(x0, self.y, max_w, 1.0),
                            radius: 0.0,
                            color: RULE_COL,
                            alpha: 1.0,
                        });
                        self.y += 10.0 * self.zoom;
                    } else {
                        self.y += 6.0 * self.zoom;
                    }
                    self.plain.push('\n');
                }
                Block::Paragraph { spans, line_idx } => {
                    self.note_line(*line_idx);
                    let ink = if in_quote { QUOTE_INK } else { BODY_INK };
                    let spans_use: Vec<Span> = if in_quote {
                        spans.iter().map(|s| Span { italic: true, ..s.clone() }).collect()
                    } else {
                        spans.clone()
                    };
                    self.layout_spans(&spans_use, x0, max_w, sz, sz * 1.58, ink);
                    self.y += sz * 0.72;
                    self.plain.push('\n');
                }
                Block::Rule { line_idx } => {
                    self.note_line(*line_idx);
                    self.y += sz * 0.45;
                    self.cmds.push(DrawCmd::Rect {
                        area: Area::new(x0, self.y, max_w, 1.2),
                        radius: 0.0,
                        color: RULE_COL,
                        alpha: 1.0,
                    });
                    self.y += sz * 0.95;
                }
                Block::CodeBlock { lang, code, line_idx } => {
                    self.note_line(*line_idx);
                    let code_sz = 13.5 * self.zoom;
                    let lh = code_sz * 1.48;
                    let pad_x = 14.0 * self.zoom;
                    let pad_y = 12.0 * self.zoom;
                    let inner_w = (max_w - pad_x * 2.0).max(80.0);

                    // Wrap long code lines cleanly inside card
                    let mut wrapped = Vec::new();
                    for raw_line in code.lines() {
                        if raw_line.is_empty() {
                            wrapped.push(String::new());
                            continue;
                        }
                        let mut cur = String::new();
                        let mut cw = 0.0;
                        for ch in raw_line.chars() {
                            let adv = self.fonts.char_width(Style::Mono, ch, code_sz);
                            if cw + adv > inner_w && !cur.is_empty() {
                                wrapped.push(std::mem::take(&mut cur));
                                cw = 0.0;
                            }
                            cur.push(ch);
                            cw += adv;
                        }
                        wrapped.push(cur);
                    }
                    if wrapped.is_empty() {
                        wrapped.push(String::new());
                    }

                    let box_h = pad_y * 2.0 + wrapped.len() as f32 * lh;
                    let card = Area::new(x0, self.y, max_w, box_h);
                    self.cmds.push(DrawCmd::Rect { area: card, radius: 7.0, color: CODE_BG, alpha: 1.0 });
                    self.cmds.push(DrawCmd::StrokeRect { area: card, radius: 7.0, width: 1.0, color: RULE_COL, alpha: 0.9 });

                    if !lang.is_empty() {
                        let l_sz = 10.5 * self.zoom;
                        let lw = self.fonts.width_styled(Style::Mono, lang, l_sz);
                        let lx = x0 + max_w - lw - pad_x * 0.8;
                        let ly = self.y + pad_y * 0.9 + l_sz * 0.7;
                        let start = self.plain.len();
                        self.cmds.push(DrawCmd::Run(TextRun {
                            x: lx,
                            y_base: ly,
                            w: lw,
                            h: l_sz,
                            size: l_sz,
                            style: Style::Mono,
                            color: DIM,
                            text: lang.clone(),
                            code_bg: false,
                            strike: false,
                            underline: false,
                            char_start: start, // not added to plain so copy skips badge
                        }));
                    }

                    let mut cy = self.y + pad_y + code_sz * 0.95;
                    for line in wrapped {
                        let start = self.plain.len();
                        self.plain.push_str(&line);
                        self.plain.push('\n');
                        if !line.is_empty() {
                            let w = self.fonts.width_styled(Style::Mono, &line, code_sz);
                            self.cmds.push(DrawCmd::Run(TextRun {
                                x: x0 + pad_x,
                                y_base: cy,
                                w,
                                h: code_sz,
                                size: code_sz,
                                style: Style::Mono,
                                color: CODE_INK,
                                text: line,
                                code_bg: false,
                                strike: false,
                                underline: false,
                                char_start: start,
                            }));
                        }
                        cy += lh;
                    }
                    self.y += box_h + sz * 0.75;
                }
                Block::MathBlock { tex, line_idx } => {
                    self.note_line(*line_idx);
                    let math_sz = 18.5 * self.zoom;
                    let pad_x = 18.0 * self.zoom;
                    let pad_y = 14.0 * self.zoom;
                    let mut mb = math::layout_math_with_macros(tex, self.fonts, math_sz, true, &mut self.macros);
                    // Macro-only definition block (e.g., $$\newcommand{\R}{\mathbb{R}}$$) produces no visual box
                    if mb.ops.is_empty() && mb.tag.is_none() {
                        continue;
                    }
                    let tag_str = mb.tag.take();
                    let tag_sz = 14.0 * self.zoom;
                    let tag_w = tag_str.as_ref().map_or(0.0, |t| self.fonts.width_styled(Style::Math, t, tag_sz) + 18.0 * self.zoom);
                    let avail_w = (max_w - pad_x * 2.0 - tag_w).max(80.0);
                    if mb.w > avail_w {
                        mb.scale(avail_w / mb.w);
                    }
                    let box_h = (mb.ascent + mb.descent).max(math_sz) + pad_y * 2.0;
                    let card = Area::new(x0, self.y, max_w, box_h);
                    self.cmds.push(DrawCmd::Rect { area: card, radius: 7.0, color: CODE_BG, alpha: 0.72 });
                    let ox = x0 + (((max_w - tag_w) - mb.w) * 0.5).max(pad_x);
                    let baseline = self.y + pad_y + mb.ascent;
                    let char_start = self.plain.len();
                    self.plain.push_str(tex);
                    let char_len = tex.len();
                    self.plain.push('\n');
                    self.cmds.push(DrawCmd::Math {
                        x: ox,
                        y_base: baseline,
                        color: HEADING_INK,
                        box_: mb,
                        char_start,
                        char_len,
                    });
                    if let Some(tag) = tag_str {
                        let tw = self.fonts.width_styled(Style::Math, &tag, tag_sz);
                        let tx = x0 + max_w - pad_x - tw;
                        let ty = self.y + box_h * 0.5 + tag_sz * 0.34;
                        let t_start = self.plain.len();
                        self.cmds.push(DrawCmd::Run(TextRun {
                            x: tx,
                            y_base: ty,
                            w: tw,
                            h: tag_sz,
                            size: tag_sz,
                            style: Style::Math,
                            color: DIM,
                            text: tag,
                            code_bg: false,
                            strike: false,
                            underline: false,
                            char_start: t_start,
                        }));
                    }
                    self.y += box_h + sz * 0.78;
                }
                Block::Quote { blocks: inner, line_idx } => {
                    self.note_line(*line_idx);
                    let start_y = self.y;
                    let bar_w = 3.0;
                    let inset = 16.0 * self.zoom;
                    self.y += 4.0 * self.zoom;
                    self.layout_blocks(inner, x0 + inset, (max_w - inset).max(100.0), true);
                    let end_y = (self.y - sz * 0.45).max(start_y + sz);
                    self.cmds.push(DrawCmd::Rect {
                        area: Area::new(x0 + 2.0, start_y + 2.0, bar_w, (end_y - start_y - 2.0).max(8.0)),
                        radius: 1.5,
                        color: ACCENT,
                        alpha: 0.72,
                    });
                    self.y = end_y + sz * 0.55;
                }
                Block::ListItem { indent, kind, spans, line_idx } => {
                    self.note_line(*line_idx);
                    let ind = (*indent).min(5) as f32 * 22.0 * self.zoom;
                    let marker_w = 24.0 * self.zoom;
                    let item_x = x0 + ind + marker_w;
                    let item_w = (max_w - ind - marker_w).max(100.0);
                    let top_y = self.y;

                    match kind {
                        ListKind::Bullet => {
                            let dot = 4.6 * self.zoom;
                            self.cmds.push(DrawCmd::Rect {
                                area: Area::new(x0 + ind + 8.0 * self.zoom, top_y + sz * 0.48, dot, dot),
                                radius: dot / 2.0,
                                color: ACCENT,
                                alpha: 0.9,
                            });
                        }
                        ListKind::Ordered(n) => {
                            let label = format!("{n}.");
                            let w = self.fonts.width_styled(Style::Regular, &label, sz * 0.92);
                            let start = self.plain.len();
                            self.cmds.push(DrawCmd::Run(TextRun {
                                x: (item_x - w - 7.0 * self.zoom).max(x0 + ind),
                                y_base: top_y + sz * 0.96,
                                w,
                                h: sz,
                                size: sz * 0.92,
                                style: Style::Regular,
                                color: DIM,
                                text: label,
                                code_bg: false,
                                strike: false,
                                underline: false,
                                char_start: start,
                            }));
                        }
                        ListKind::Task { checked, line_idx: task_line } => {
                            let box_sz = 14.5 * self.zoom;
                            let bx = x0 + ind + 3.0 * self.zoom;
                            let by = top_y + sz * 0.16;
                            let rect = Area::new(bx, by, box_sz, box_sz);
                            if *checked {
                                self.cmds.push(DrawCmd::Rect { area: rect, radius: 3.5, color: OK, alpha: 0.95 });
                                self.cmds.push(DrawCmd::Check { area: rect, color: EDGE });
                            } else {
                                self.cmds.push(DrawCmd::Rect { area: rect, radius: 3.5, color: CODE_BG, alpha: 1.0 });
                                self.cmds.push(DrawCmd::StrokeRect { area: rect, radius: 3.5, width: 1.4, color: DIM, alpha: 0.9 });
                            }
                            self.checks.push(CheckHit { rect: Area::new(bx - 3.0, by - 3.0, box_sz + 6.0, box_sz + 6.0), line_idx: *task_line });
                        }
                    }

                    let ink = match kind {
                        ListKind::Task { checked: true, .. } => DIM,
                        _ if in_quote => QUOTE_INK,
                        _ => BODY_INK,
                    };
                    self.layout_spans(spans, item_x, item_w, sz, sz * 1.52, ink);
                    self.y += sz * 0.30;
                    self.plain.push('\n');
                }
                Block::Table { headers, aligns, rows, line_idx } => {
                    self.note_line(*line_idx);
                    self.layout_table(headers, aligns, rows, x0, max_w);
                    self.y += sz * 0.80;
                }
            }
        }
    }

    fn layout_table(&mut self, headers: &[Vec<Span>], aligns: &[Align], rows: &[Vec<Vec<Span>>], x0: f32, max_w: f32) {
        let ncols = aligns.len().max(1);
        let t_sz = self.base_size() * 0.90;
        let pad_x = 10.0 * self.zoom;
        let pad_y = 8.0 * self.zoom;
        let col_w = max_w / ncols as f32;
        let start_y = self.y;

        // Measure & draw header + rows
        let mut all_rows: Vec<(bool, &[Vec<Span>])> = Vec::with_capacity(1 + rows.len());
        all_rows.push((true, headers));
        for r in rows {
            all_rows.push((false, r));
        }

        let mut row_tops = Vec::new();
        for (ri, (is_hdr, cells)) in all_rows.iter().enumerate() {
            let ry = self.y;
            row_tops.push(ry);
            let bg = if *is_hdr {
                TABLE_HDR_BG
            } else if ri % 2 == 0 {
                TABLE_ALT_BG
            } else {
                CANVAS
            };
            // Reserve placeholder rect cmd index so we can patch row height once cells wrap
            let rect_idx = self.cmds.len();
            self.cmds.push(DrawCmd::Rect { area: Area::new(x0, ry, max_w, 1.0), radius: 0.0, color: bg, alpha: 1.0 });

            let mut max_bottom = ry + pad_y + t_sz * 1.35;
            for (ci, cell) in cells.iter().enumerate().take(ncols) {
                let cx = x0 + ci as f32 * col_w + pad_x;
                let cw = (col_w - pad_x * 2.0).max(24.0);
                let saved_y = self.y;
                self.y = ry + pad_y;
                let cell_spans: Vec<Span> = if *is_hdr {
                    cell.iter().map(|s| Span { bold: true, ..s.clone() }).collect()
                } else {
                    cell.clone()
                };
                let ink = if *is_hdr { HEADING_INK } else { BODY_INK };
                self.layout_spans_aligned(&cell_spans, cx, cw, t_sz, t_sz * 1.42, ink, aligns[ci]);
                max_bottom = max_bottom.max(self.y);
                self.y = saved_y;
                self.plain.push('\t');
            }
            self.plain.push('\n');
            let row_h = (max_bottom - ry) + pad_y * 0.7;
            if let DrawCmd::Rect { area, .. } = &mut self.cmds[rect_idx] {
                area.h = row_h;
            }
            // Horizontal row separator
            self.cmds.push(DrawCmd::Rect {
                area: Area::new(x0, ry + row_h, max_w, 1.0),
                radius: 0.0,
                color: RULE_COL,
                alpha: 0.9,
            });
            self.y = ry + row_h;
        }
        let total_h = self.y - start_y;
        // Vertical column separators + outer border
        for ci in 1..ncols {
            self.cmds.push(DrawCmd::Rect {
                area: Area::new(x0 + ci as f32 * col_w, start_y, 1.0, total_h),
                radius: 0.0,
                color: RULE_COL,
                alpha: 0.75,
            });
        }
        self.cmds.push(DrawCmd::StrokeRect {
            area: Area::new(x0, start_y, max_w, total_h),
            radius: 5.0,
            width: 1.0,
            color: RULE_COL,
            alpha: 1.0,
        });
    }

    fn layout_spans(&mut self, spans: &[Span], x0: f32, max_w: f32, size: f32, line_h: f32, default_ink: Rgb) {
        self.layout_spans_aligned(spans, x0, max_w, size, line_h, default_ink, Align::Left);
    }

    fn layout_spans_aligned(
        &mut self,
        spans: &[Span],
        x0: f32,
        max_w: f32,
        size: f32,
        line_h: f32,
        default_ink: Rgb,
        align: Align,
    ) {
        // Tokenize into words + spaces + inline math boxes preserving styling
        struct Piece<'a> {
            text: &'a str,
            span: &'a Span,
            style: Style,
            sz: f32,
            w: f32,
            is_space: bool,
            math_box: Option<MathBox>,
        }
        let mut pieces = Vec::new();
        for sp in spans {
            if sp.math {
                let mut mb = math::layout_math_with_macros(&sp.text, self.fonts, size * 1.04, false, &mut self.macros);
                if mb.w > max_w && mb.w > 1.0 {
                    mb.scale(max_w / mb.w);
                }
                let w = mb.w + 3.0;
                pieces.push(Piece {
                    text: &sp.text,
                    span: sp,
                    style: Style::Math,
                    sz: size * 1.04,
                    w,
                    is_space: false,
                    math_box: Some(mb),
                });
                continue;
            }
            let style = sp.style();
            let sz = if sp.code { size * 0.88 } else { size };
            let mut idx = 0;
            let bytes = sp.text.as_bytes();
            while idx < bytes.len() {
                let is_sp = bytes[idx].is_ascii_whitespace();
                let start = idx;
                while idx < bytes.len() && bytes[idx].is_ascii_whitespace() == is_sp {
                    idx += 1;
                }
                let tok = &sp.text[start..idx];
                let w = self.fonts.width_styled(style, tok, sz);
                pieces.push(Piece { text: tok, span: sp, style, sz, w, is_space: is_sp, math_box: None });
            }
        }

        // Greedy word wrap into visual lines
        let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
        let mut line_ws: Vec<f32> = vec![0.0];
        for (pi, pc) in pieces.iter().enumerate() {
            let cur_w = *line_ws.last().unwrap();
            let cur_empty = lines.last().unwrap().is_empty();
            if pc.is_space && cur_empty {
                continue;
            }
            let extra = if pc.span.code { 7.0 } else { 0.0 };
            if !cur_empty && cur_w + pc.w + extra > max_w && !pc.is_space {
                lines.push(Vec::new());
                line_ws.push(0.0);
            }
            lines.last_mut().unwrap().push(pi);
            *line_ws.last_mut().unwrap() += pc.w + if pc.span.code { 5.0 } else { 0.0 };
        }

        // Emit runs line-by-line (expanding line height cleanly when tall inline math is present)
        let default_asc = size * 0.96;
        let default_desc = (line_h - default_asc).max(size * 0.32);
        for (li, line_pcs) in lines.into_iter().enumerate() {
            let mut end = line_pcs.len();
            while end > 0 && pieces[line_pcs[end - 1]].is_space {
                end -= 1;
            }
            let slice = &line_pcs[..end];
            if slice.is_empty() && li > 0 {
                continue;
            }
            let mut line_asc = default_asc;
            let mut line_desc = default_desc;
            for &pi in slice {
                if let Some(mb) = &pieces[pi].math_box {
                    line_asc = line_asc.max(mb.ascent + size * 0.14);
                    line_desc = line_desc.max(mb.descent + size * 0.18);
                }
            }
            let used_w: f32 = slice.iter().map(|&pi| pieces[pi].w + if pieces[pi].span.code { 5.0 } else { 0.0 }).sum();
            let mut cx = match align {
                Align::Left => x0,
                Align::Center => x0 + ((max_w - used_w) / 2.0).max(0.0),
                Align::Right => x0 + (max_w - used_w).max(0.0),
            };
            let y_base = self.y + line_asc;

            let mut k = 0;
            while k < slice.len() {
                let first = &pieces[slice[k]];
                if let Some(mb) = &first.math_box {
                    let char_start = self.plain.len();
                    self.plain.push_str(first.text);
                    let char_len = first.text.len();
                    let col = if first.span.link.is_some() { ACCENT } else { HEADING_INK };
                    self.cmds.push(DrawCmd::Math {
                        x: cx + 1.5,
                        y_base,
                        color: col,
                        box_: mb.clone(),
                        char_start,
                        char_len,
                    });
                    cx += first.w;
                    k += 1;
                    continue;
                }
                let mut text = String::from(first.text);
                let mut w = first.w;
                let mut m = k + 1;
                while m < slice.len() {
                    let nxt = &pieces[slice[m]];
                    if nxt.math_box.is_none()
                        && nxt.style == first.style
                        && nxt.span.code == first.span.code
                        && nxt.span.strike == first.span.strike
                        && nxt.span.link == first.span.link
                        && !first.span.code
                    {
                        text.push_str(nxt.text);
                        w += nxt.w;
                        m += 1;
                    } else {
                        break;
                    }
                }
                let pad_code = if first.span.code { 2.5 } else { 0.0 };
                cx += pad_code;
                let color = if first.span.link.is_some() {
                    ACCENT
                } else if first.span.code {
                    CODE_INK
                } else {
                    default_ink
                };
                let char_start = self.plain.len();
                self.plain.push_str(&text);
                if let Some(url) = &first.span.link {
                    self.links.push(LinkHit {
                        rect: Area::new(cx, y_base - first.sz * 0.9, w, first.sz * 1.25),
                        target: url.clone(),
                    });
                }
                self.cmds.push(DrawCmd::Run(TextRun {
                    x: cx,
                    y_base,
                    w,
                    h: first.sz,
                    size: first.sz,
                    style: first.style,
                    color,
                    text,
                    code_bg: first.span.code,
                    strike: first.span.strike,
                    underline: first.span.link.is_some(),
                    char_start,
                }));
                cx += w + pad_code;
                k = m;
            }
            self.plain.push(' ');
            self.y += line_asc + line_desc;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headings_lists_tasks_tables_and_code() {
        let src = "\
# Main Title

Hello **bold**, *italic*, `code`, ~~gone~~, and [link](https://example.com).

- [ ] Todo one
- [x] Done two
  - Nested bullet

> Quoted line

```rust
fn main() {}
```

| Name | Score |
|:---|---:|
| Corpeti | 98.3 |
";
        let blocks = parse(src);
        assert!(matches!(blocks[0], Block::Heading { level: 1, .. }));
        assert!(matches!(blocks[1], Block::Paragraph { .. }));
        assert!(matches!(blocks[2], Block::ListItem { kind: ListKind::Task { checked: false, .. }, .. }));
        assert!(matches!(blocks[3], Block::ListItem { kind: ListKind::Task { checked: true, .. }, .. }));
        assert!(matches!(blocks[4], Block::ListItem { indent: 1, kind: ListKind::Bullet, .. }));
        assert!(matches!(blocks[5], Block::Quote { .. }));
        assert!(matches!(blocks[6], Block::CodeBlock { .. }));
        assert!(matches!(blocks[7], Block::Table { .. }));
    }

    #[test]
    fn toggles_task_checkbox_in_source() {
        let mut s = String::from("# Tasks\n- [ ] First\n- [x] Second\n");
        assert!(toggle_task_line(&mut s, 1));
        assert_eq!(s, "# Tasks\n- [x] First\n- [x] Second\n");
        assert!(toggle_task_line(&mut s, 2));
        assert_eq!(s, "# Tasks\n- [x] First\n- [ ] Second\n");
    }

    #[test]
    fn parses_inline_and_display_math_without_currency_false_positives() {
        let spans = parse_inlines("Costs $5 and $10, while $E = mc^2$ and $\\alpha + \\beta$ are math.");
        assert_eq!(spans.iter().filter(|s| s.math).count(), 2);
        assert!(spans.iter().any(|s| s.math && s.text == "E = mc^2"));
        assert!(spans.iter().any(|s| s.math && s.text == "\\alpha + \\beta"));

        let blocks = parse("$$\n\\frac{a}{b}\n$$\n\n```math\nx^2 + y^2 = r^2\n```\n");
        assert!(matches!(&blocks[0], Block::MathBlock { tex, .. } if tex.contains("\\frac{a}{b}")));
        assert!(matches!(&blocks[1], Block::MathBlock { tex, .. } if tex.contains("x^2")));
    }

    #[test]
    fn layout_produces_headings_links_checks_and_find() {
        let src = "# Hello\n\nVisit [Corpeti](https://example.com).\n\n- [ ] Check me\n";
        let blocks = parse(src);
        let fonts = Fonts::default();
        let lay = MdLayout::build(&blocks, &fonts, 800.0, 1.0, 6);
        assert_eq!(lay.headings.len(), 1);
        assert_eq!(lay.headings[0].slug, "hello");
        assert_eq!(lay.links.len(), 1);
        assert_eq!(lay.links[0].target, "https://example.com");
        assert_eq!(lay.checks.len(), 1);
        assert_eq!(lay.find("corpeti").len(), 1);
        // Bidirectional scroll-sync anchors are strictly monotonic and invertible
        let y_mid = lay.line_to_y(3.0);
        let l_back = lay.y_to_line(y_mid);
        assert!((l_back - 3.0).abs() < 0.05, "roundtrip line_to_y/y_to_line: {l_back}");
    }
}
