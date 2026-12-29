//! Full-featured Markdown parser, outline extractor, and calm dark-theme reader renderer.
//!
//! Supports CommonMark + GFM: headings (ATX & Setext), YAML frontmatter, reference links & images,
//! local/remote PNG/JPEG/SVG images & README badges, GitHub/Obsidian callouts, footnotes,
//! collapsible `<details>`, inline HTML (`<kbd>`, `<mark>`, `<sub>`, `<sup>`, `<br>`, `<img>`,
//! entities, comments), definition lists, syntax-highlighted code blocks with Copy button,
//! native Mermaid flowcharts & sequence diagrams, native LaTeX math, tables, and task lists.

use crate::math::{self, MacroEnv, MathBox};
use crate::md_highlight::{highlight_code, render_mermaid};
use crate::md_media::{draw_badge_pill, ImageStore, ImgState};
use crate::paint::{Area, Fonts, Frame, Painter, Rgb, Style, ACCENT, ALERT, BAR, CANVAS, CODE_BG, DIM, EDGE, OK, RAISED, TEXT};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use tiny_skia::Pixmap;

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub math: bool,
    pub strike: bool,
    pub kbd: bool,
    pub mark: bool,
    pub sub: bool,
    pub sup: bool,
    pub hard_break: bool,
    /// Inline image `(src, optional_logical_width)`.
    pub image: Option<(String, Option<f32>)>,
    pub link: Option<String>,
}

impl Span {
    fn plain(text: impl Into<String>) -> Self {
        Span {
            text: text.into(),
            bold: false,
            italic: false,
            code: false,
            math: false,
            strike: false,
            kbd: false,
            mark: false,
            sub: false,
            sup: false,
            hard_break: false,
            image: None,
            link: None,
        }
    }

    fn style(&self) -> Style {
        if self.code || self.kbd {
            Style::Mono
        } else if self.bold && self.italic {
            Style::BoldItalic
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalloutKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl CalloutKind {
    fn from_tag(tag: &str) -> Option<Self> {
        match tag.trim().to_ascii_uppercase().as_str() {
            "NOTE" | "INFO" => Some(CalloutKind::Note),
            "TIP" | "HINT" => Some(CalloutKind::Tip),
            "IMPORTANT" => Some(CalloutKind::Important),
            "WARNING" | "WARN" => Some(CalloutKind::Warning),
            "CAUTION" | "DANGER" => Some(CalloutKind::Caution),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            CalloutKind::Note => "Note",
            CalloutKind::Tip => "Tip",
            CalloutKind::Important => "Important",
            CalloutKind::Warning => "Warning",
            CalloutKind::Caution => "Caution",
        }
    }

    fn color(self) -> Rgb {
        match self {
            CalloutKind::Note => [0x6e, 0xa8, 0xfe],
            CalloutKind::Tip => OK,
            CalloutKind::Important => [0xc7, 0x92, 0xea],
            CalloutKind::Warning => ACCENT,
            CalloutKind::Caution => ALERT,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ListKind {
    Bullet,
    Ordered(usize),
    Task { checked: bool, line_idx: usize },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Frontmatter { fields: Vec<(String, String)>, line_idx: usize },
    Heading { level: u8, spans: Vec<Span>, plain: String, slug: String, line_idx: usize },
    Paragraph { spans: Vec<Span>, center: bool, line_idx: usize },
    CodeBlock { lang: String, code: String, line_idx: usize },
    Mermaid { code: String, line_idx: usize },
    MathBlock { tex: String, line_idx: usize },
    Quote { blocks: Vec<Block>, line_idx: usize },
    Callout { kind: CalloutKind, title: String, blocks: Vec<Block>, line_idx: usize },
    Details { summary: String, blocks: Vec<Block>, id: usize, line_idx: usize },
    ListItem { indent: usize, kind: ListKind, spans: Vec<Span>, line_idx: usize },
    DefList { term: Vec<Span>, defs: Vec<Vec<Span>>, line_idx: usize },
    Table { headers: Vec<Vec<Span>>, aligns: Vec<Align>, rows: Vec<Vec<Vec<Span>>>, line_idx: usize },
    Footnotes { items: Vec<(String, usize, Vec<Span>)>, line_idx: usize },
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

#[derive(Default)]
struct ParseCtx {
    refs: HashMap<String, String>,
    fn_defs: HashMap<String, String>,
    fn_order: Vec<String>,
    next_details_id: usize,
}

impl ParseCtx {
    fn register_fn_use(&mut self, id: &str) -> usize {
        if let Some(pos) = self.fn_order.iter().position(|x| x == id) {
            pos + 1
        } else {
            self.fn_order.push(id.to_string());
            self.fn_order.len()
        }
    }
}

pub fn parse(src: &str) -> Vec<Block> {
    let cleaned = strip_html_comments(src);
    let raw_lines: Vec<&str> = cleaned.lines().collect();
    let mut ctx = ParseCtx::default();
    let mut out = Vec::new();
    let mut start = 0usize;

    // 1) Optional YAML frontmatter at top of document
    if raw_lines.first().is_some_and(|l| l.trim() == "---") {
        if let Some((fields, next_i)) = parse_frontmatter(&raw_lines) {
            out.push(Block::Frontmatter { fields, line_idx: 0 });
            start = next_i;
        }
    }

    // 2) Pre-scan reference link definitions `[id]: url` and footnote defs `[^id]: text`
    let mut skip_line = vec![false; raw_lines.len()];
    let mut in_fence = false;
    let mut fence_ch = '`';
    let mut i = start;
    while i < raw_lines.len() {
        let t = raw_lines[i].trim();
        if !in_fence {
            if let Some((ch, _, _)) = parse_fence_open(t) {
                in_fence = true;
                fence_ch = ch;
                i += 1;
                continue;
            }
            if let Some((id, first_body)) = parse_footnote_def_line(raw_lines[i]) {
                skip_line[i] = true;
                let mut body = first_body.to_string();
                let mut j = i + 1;
                while j < raw_lines.len() {
                    if raw_lines[j].starts_with("  ") || raw_lines[j].starts_with('\t') {
                        skip_line[j] = true;
                        if !body.is_empty() {
                            body.push(' ');
                        }
                        body.push_str(raw_lines[j].trim());
                        j += 1;
                    } else {
                        break;
                    }
                }
                ctx.fn_defs.insert(id, body);
                i = j;
                continue;
            }
            if let Some((id, url)) = parse_ref_def_line(t) {
                ctx.refs.insert(id, url);
                skip_line[i] = true;
                i += 1;
                continue;
            }
        } else if t.len() >= 3 && t.chars().all(|c| c == fence_ch) {
            in_fence = false;
        }
        i += 1;
    }

    // Build filtered slice preserving original line numbers via empty lines for skipped defs
    let filtered: Vec<&str> = raw_lines
        .iter()
        .enumerate()
        .skip(start)
        .map(|(idx, &l)| if skip_line[idx] { "" } else { l })
        .collect();

    out.extend(parse_lines(&filtered, start, &mut ctx));

    // 3) Append Footnotes section if any defined footnotes were referenced (or defined)
    let mut fn_items = Vec::new();
    let mut emitted = HashSet::new();
    let order = ctx.fn_order.clone();
    for (idx, id) in order.iter().enumerate() {
        if let Some(body) = ctx.fn_defs.get(id).cloned() {
            emitted.insert(id.clone());
            let spans = parse_inlines_ctx(&body, &mut ctx);
            fn_items.push((id.clone(), idx + 1, spans));
        }
    }
    if !fn_items.is_empty() {
        out.push(Block::Footnotes { items: fn_items, line_idx: raw_lines.len() });
    }
    out
}

fn strip_html_comments(src: &str) -> String {
    if !src.contains("<!--") {
        return src.to_string();
    }
    // Strip <!-- ... --> outside fenced code blocks, preserving '\n' count for scroll sync
    let mut res = String::with_capacity(src.len());
    let mut in_code = false;
    let mut in_comment = false;
    for line in src.split_inclusive('\n') {
        let trimmed = line.trim();
        if !in_comment && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            in_code = !in_code;
            res.push_str(line);
            continue;
        }
        if in_code {
            res.push_str(line);
            continue;
        }
        let mut s = line;
        while !s.is_empty() {
            if in_comment {
                if let Some(end) = s.find("-->") {
                    in_comment = false;
                    s = &s[end + 3..];
                } else {
                    if s.ends_with('\n') {
                        res.push('\n');
                    }
                    s = "";
                }
            } else if let Some(st) = s.find("<!--") {
                res.push_str(&s[..st]);
                in_comment = true;
                s = &s[st + 4..];
            } else {
                res.push_str(s);
                s = "";
            }
        }
    }
    res
}

fn parse_frontmatter(lines: &[&str]) -> Option<(Vec<(String, String)>, usize)> {
    let mut fields = Vec::new();
    for (i, &l) in lines.iter().enumerate().skip(1).take(32) {
        let t = l.trim();
        if t == "---" || t == "..." {
            return (!fields.is_empty()).then_some((fields, i + 1));
        }
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once(':') {
            let k = k.trim();
            if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                let v = v.trim().trim_matches('"').trim_matches('\'').to_string();
                fields.push((k.to_string(), v));
            } else {
                return None;
            }
        } else if t.starts_with("- ") {
            if let Some(last) = fields.last_mut() {
                if !last.1.is_empty() {
                    last.1.push_str(", ");
                }
                last.1.push_str(t[2..].trim());
            }
        } else {
            return None;
        }
    }
    None
}

fn parse_ref_def_line(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix('[')?;
    if rest.starts_with('^') {
        return None;
    }
    let close = rest.find("]:")?;
    let id = rest[..close].trim();
    if id.is_empty() || id.contains('[') || id.contains(']') {
        return None;
    }
    let after = rest[close + 2..].trim();
    if after.is_empty() {
        return None;
    }
    let url = after.split_whitespace().next()?;
    let url = url.strip_prefix('<').and_then(|u| u.strip_suffix('>')).unwrap_or(url);
    Some((id.to_ascii_lowercase(), url.to_string()))
}

fn parse_footnote_def_line(raw: &str) -> Option<(String, &str)> {
    let rest = raw.trim_start().strip_prefix("[^")?;
    let close = rest.find("]:")?;
    let id = rest[..close].trim();
    if id.is_empty() || id.contains(char::is_whitespace) {
        return None;
    }
    Some((id.to_string(), rest[close + 2..].trim()))
}

fn parse_lines(lines: &[&str], base_line: usize, ctx: &mut ParseCtx) -> Vec<Block> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Collapsible HTML `<details>` block
        if trimmed.to_ascii_lowercase().starts_with("<details") {
            let start_line = base_line + i;
            let mut summary = String::from("Details");
            let mut inner_lines: Vec<&str> = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                let lt = lines[j].trim();
                let low = lt.to_ascii_lowercase();
                if low.starts_with("</details") {
                    j += 1;
                    break;
                }
                if low.contains("<summary") {
                    if let Some(st) = low.find("<summary") {
                        if let Some(gt) = lt[st..].find('>') {
                            let after = &lt[st + gt + 1..];
                            let end = after.to_ascii_lowercase().find("</summary>").unwrap_or(after.len());
                            let s = decode_html_entities(after[..end].trim());
                            if !s.is_empty() {
                                summary = s;
                            }
                        }
                    }
                    j += 1;
                    continue;
                }
                inner_lines.push(lines[j]);
                j += 1;
            }
            let id = ctx.next_details_id;
            ctx.next_details_id += 1;
            let inner = parse_lines(&inner_lines, start_line + 1, ctx);
            out.push(Block::Details { summary, blocks: inner, id, line_idx: start_line });
            i = j;
            continue;
        }

        // Fenced code block ``` or ~~~ (```math/latex -> MathBlock, ```mermaid -> Mermaid)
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
            let lang_low = lang.to_ascii_lowercase();
            if matches!(lang_low.as_str(), "math" | "latex" | "tex") {
                out.push(Block::MathBlock { tex: code_lines.join("\n"), line_idx: start_line });
            } else if lang_low == "mermaid" {
                out.push(Block::Mermaid { code: code_lines.join("\n"), line_idx: start_line });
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
            let spans = parse_inlines_ctx(rest, ctx);
            let plain = plain_text(&spans);
            let slug = slugify(&plain);
            out.push(Block::Heading { level, spans, plain, slug, line_idx: base_line + i });
            i += 1;
            continue;
        }

        // HTML Heading <h1>..<h6> or <hr>
        if let Some((lvl, inner)) = parse_html_heading(trimmed) {
            let spans = parse_inlines_ctx(inner, ctx);
            let plain = plain_text(&spans);
            let slug = slugify(&plain);
            out.push(Block::Heading { level: lvl, spans, plain, slug, line_idx: base_line + i });
            i += 1;
            continue;
        }
        if matches!(trimmed.to_ascii_lowercase().as_str(), "<hr>" | "<hr/>" | "<hr />") || is_rule(trimmed) {
            out.push(Block::Rule { line_idx: base_line + i });
            i += 1;
            continue;
        }

        // Centered wrapper <div align="center"> / <p align="center">
        if let Some((centered_inner, consumed)) = parse_centered_html_block(lines, i) {
            let spans = parse_inlines_ctx(&centered_inner, ctx);
            if !spans.is_empty() {
                out.push(Block::Paragraph { spans, center: true, line_idx: base_line + i });
            }
            i += consumed;
            continue;
        }

        // Blockquote or GitHub/Obsidian Callout (> [!NOTE] ...)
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
            if let Some((kind, custom_title)) = q_lines.first().and_then(|l| parse_callout_header(l)) {
                let title = if custom_title.is_empty() { kind.label().to_string() } else { custom_title };
                let inner = parse_lines(&q_lines[1..], start_line + 1, ctx);
                out.push(Block::Callout { kind, title, blocks: inner, line_idx: start_line });
            } else {
                let inner = parse_lines(&q_lines, start_line, ctx);
                out.push(Block::Quote { blocks: inner, line_idx: start_line });
            }
            continue;
        }

        // GFM Table (header row + separator row)
        if i + 1 < lines.len() && raw.contains('|') {
            if let Some(aligns) = parse_table_sep(lines[i + 1]) {
                let start_line = base_line + i;
                let header_cells = split_table_row(raw);
                if header_cells.len() == aligns.len() && !aligns.is_empty() {
                    let headers: Vec<Vec<Span>> = header_cells.into_iter().map(|c| parse_inlines_ctx(&c, ctx)).collect();
                    i += 2;
                    let mut rows = Vec::new();
                    while i < lines.len() {
                        let r = lines[i].trim();
                        if r.is_empty() || !r.contains('|') {
                            break;
                        }
                        let mut cells = split_table_row(lines[i]);
                        cells.resize(aligns.len(), String::new());
                        rows.push(cells.into_iter().take(aligns.len()).map(|c| parse_inlines_ctx(&c, ctx)).collect());
                        i += 1;
                    }
                    out.push(Block::Table { headers, aligns, rows, line_idx: start_line });
                    continue;
                }
            }
        }

        // List item (unordered, ordered, or task checkbox) with indented continuation
        if let Some((indent, kind, content)) = parse_list_item(raw, base_line + i) {
            let start_line = base_line + i;
            let mut full = content.to_string();
            i += 1;
            while i < lines.len() {
                let nxt = lines[i];
                let nt = nxt.trim();
                if nt.is_empty()
                    || parse_list_item(nxt, base_line + i).is_some()
                    || parse_fence_open(nt).is_some()
                    || parse_atx_heading(nt).is_some()
                    || nt.starts_with('>')
                    || is_rule(nt)
                {
                    break;
                }
                if nxt.starts_with("  ") || nxt.starts_with('\t') {
                    full.push(' ');
                    full.push_str(nt);
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(Block::ListItem { indent, kind, spans: parse_inlines_ctx(&full, ctx), line_idx: start_line });
            continue;
        }

        // Setext heading: `Title\n===` or `Subtitle\n---`
        if i + 1 < lines.len() {
            let nxt = lines[i + 1].trim();
            if nxt.len() >= 2 && (nxt.chars().all(|c| c == '=') || nxt.chars().all(|c| c == '-')) {
                let level = if nxt.starts_with('=') { 1 } else { 2 };
                let spans = parse_inlines_ctx(trimmed, ctx);
                let plain = plain_text(&spans);
                let slug = slugify(&plain);
                out.push(Block::Heading { level, spans, plain, slug, line_idx: base_line + i });
                i += 2;
                continue;
            }
        }

        // Definition list: `Term\n: Definition`
        if i + 1 < lines.len() && lines[i + 1].trim_start().starts_with(": ") {
            let start_line = base_line + i;
            let term = parse_inlines_ctx(trimmed, ctx);
            let mut defs = Vec::new();
            i += 1;
            while i < lines.len() {
                let lt = lines[i].trim_start();
                if let Some(rest) = lt.strip_prefix(": ") {
                    defs.push(parse_inlines_ctx(rest.trim(), ctx));
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(Block::DefList { term, defs, line_idx: start_line });
            continue;
        }

        // Paragraph: collect contiguous prose lines (preserving hard line breaks)
        let start_line = base_line + i;
        let mut para = String::new();
        while i < lines.len() {
            let l = lines[i];
            let lt = l.trim();
            if lt.is_empty()
                || parse_fence_open(lt).is_some()
                || lt.starts_with("$$")
                || parse_atx_heading(lt).is_some()
                || parse_html_heading(lt).is_some()
                || lt.to_ascii_lowercase().starts_with("<details")
                || is_rule(lt)
                || lt.starts_with('>')
                || parse_list_item(l, base_line + i).is_some()
                || (i + 1 < lines.len() && l.contains('|') && parse_table_sep(lines[i + 1]).is_some())
            {
                break;
            }
            // Stop before a Setext underline on the next line if para already has text
            if !para.is_empty() && i + 1 < lines.len() {
                let nxt = lines[i + 1].trim();
                if nxt.len() >= 2 && (nxt.chars().all(|c| c == '=') || nxt.chars().all(|c| c == '-')) {
                    break;
                }
            }
            let hard = l.ends_with("  ") || lt.ends_with('\\');
            let piece = if lt.ends_with('\\') { lt.trim_end_matches('\\') } else { lt };
            if !para.is_empty() {
                para.push(' ');
            }
            para.push_str(piece);
            if hard {
                para.push_str("<br>");
            }
            i += 1;
        }
        if !para.is_empty() {
            out.push(Block::Paragraph { spans: parse_inlines_ctx(&para, ctx), center: false, line_idx: start_line });
        }
    }
    out
}

fn parse_callout_header(line: &str) -> Option<(CalloutKind, String)> {
    let t = line.trim();
    let rest = t.strip_prefix("[!")?;
    let end = rest.find(']')?;
    let kind = CalloutKind::from_tag(&rest[..end])?;
    let title = rest[end + 1..].trim().to_string();
    Some((kind, title))
}

fn parse_html_heading(trimmed: &str) -> Option<(u8, &str)> {
    let low = trimmed.to_ascii_lowercase();
    for lvl in 1..=6u8 {
        let open = format!("<h{lvl}");
        let close = format!("</h{lvl}>");
        if low.starts_with(&open) && low.ends_with(&close) {
            let gt = trimmed.find('>')?;
            return Some((lvl, trimmed[gt + 1..trimmed.len() - close.len()].trim()));
        }
    }
    None
}

fn parse_centered_html_block(lines: &[&str], idx: usize) -> Option<(String, usize)> {
    let t = lines[idx].trim();
    let low = t.to_ascii_lowercase();
    let tag = if low.starts_with("<p ") && low.contains("align=\"center\"") {
        "p"
    } else if low.starts_with("<div ") && low.contains("align=\"center\"") {
        "div"
    } else {
        return None;
    };
    let close_tag = format!("</{tag}>");
    let gt = t.find('>')?;
    let mut acc = String::new();
    let rest0 = &t[gt + 1..];
    if let Some(end) = rest0.to_ascii_lowercase().find(&close_tag) {
        return Some((rest0[..end].trim().to_string(), 1));
    }
    if !rest0.trim().is_empty() {
        acc.push_str(rest0.trim());
    }
    let mut j = idx + 1;
    while j < lines.len() {
        let lt = lines[j].trim();
        if let Some(end) = lt.to_ascii_lowercase().find(&close_tag) {
            let before = lt[..end].trim();
            if !before.is_empty() {
                if !acc.is_empty() {
                    acc.push(' ');
                }
                acc.push_str(before);
            }
            return Some((acc, j - idx + 1));
        }
        if !lt.is_empty() {
            if !acc.is_empty() {
                acc.push(' ');
            }
            acc.push_str(lt);
        }
        j += 1;
    }
    Some((acc, j - idx))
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

    if let Some(first) = s.chars().next() {
        if matches!(first, '-' | '*' | '+') {
            if let Some(after) = s[1..].strip_prefix(' ').or_else(|| s[1..].strip_prefix('\t')) {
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

#[cfg(test)]
pub fn parse_inlines(s: &str) -> Vec<Span> {
    let mut ctx = ParseCtx::default();
    parse_inlines_ctx(s, &mut ctx)
}

fn parse_inlines_ctx(s: &str, ctx: &mut ParseCtx) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut buf = String::new();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    let flush = |out: &mut Vec<Span>, buf: &mut String| {
        if !buf.is_empty() {
            out.push(Span::plain(decode_html_entities(&std::mem::take(buf))));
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
        // Inline math: $$...$$ or $...$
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
        // Inline HTML tags (<br>, <img>, <kbd>, <mark>, <sub>, <sup>, <b>, <i>, <a>, <code>, <s>, <del>)
        if b == b'<' {
            if let Some((html_spans, next_i)) = parse_inline_html(s, i, ctx) {
                flush(&mut out, &mut buf);
                out.extend(html_spans);
                i = next_i;
                continue;
            }
            // Autolink <https://...>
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
        // Image ![alt](url) or ![alt][ref]
        if b == b'!' && i + 1 < len && bytes[i + 1] == b'[' {
            if let Some((label, url, next_i)) = parse_link_or_ref(s, i + 1, &ctx.refs) {
                flush(&mut out, &mut buf);
                out.push(Span {
                    text: decode_html_entities(label),
                    image: Some((url, None)),
                    ..Span::plain("")
                });
                i = next_i;
                continue;
            }
        }
        // Footnote reference [^id]
        if b == b'[' && i + 2 < len && bytes[i + 1] == b'^' {
            if let Some(end_rel) = s[i + 2..].find(']') {
                let id = &s[i + 2..i + 2 + end_rel];
                if !id.is_empty() && !id.contains(char::is_whitespace) && ctx.fn_defs.contains_key(id) {
                    flush(&mut out, &mut buf);
                    let num = ctx.register_fn_use(id);
                    out.push(Span {
                        text: format!("[{num}]"),
                        sup: true,
                        link: Some(format!("#fn-{id}")),
                        ..Span::plain("")
                    });
                    i = i + 3 + end_rel;
                    continue;
                }
            }
        }
        // Link [label](url), [label][ref], [label][], or shortcut [label]
        if b == b'[' {
            if let Some((label, url, next_i)) = parse_link_or_ref(s, i, &ctx.refs) {
                flush(&mut out, &mut buf);
                let mut inner = parse_inlines_ctx(label, ctx);
                for sp in &mut inner {
                    sp.link = Some(url.clone());
                }
                if inner.is_empty() {
                    out.push(Span { text: url.clone(), link: Some(url), ..Span::plain("") });
                } else {
                    out.extend(inner);
                }
                i = next_i;
                continue;
            }
        }
        // Bare GFM autolink: https://... or http://...
        if (s[i..].starts_with("https://") || s[i..].starts_with("http://"))
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let mut end = i;
            while end < len && !bytes[end].is_ascii_whitespace() && !matches!(bytes[end], b'<' | b'>' | b'"' | b'\'') {
                end += 1;
            }
            let mut url = &s[i..end];
            while url.ends_with(['.', ',', ';', ':', '!', '?', ')']) {
                if url.ends_with(')') && url.matches('(').count() >= url.matches(')').count() {
                    break;
                }
                url = &url[..url.len() - 1];
            }
            if url.len() > 10 {
                flush(&mut out, &mut buf);
                out.push(Span { text: url.to_string(), link: Some(url.to_string()), ..Span::plain("") });
                i += url.len();
                continue;
            }
        }
        // Strikethrough ~~...~~
        if b == b'~' && i + 1 < len && bytes[i + 1] == b'~' {
            if let Some(end_rel) = s[i + 2..].find("~~") {
                if end_rel > 0 {
                    flush(&mut out, &mut buf);
                    let mut inner = parse_inlines_ctx(&s[i + 2..i + 2 + end_rel], ctx);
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
                    let mut inner = parse_inlines_ctx(&s[i + 3..i + 3 + end_rel], ctx);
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
                    let mut inner = parse_inlines_ctx(&s[i + 2..i + 2 + end_rel], ctx);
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
                    let mut inner = parse_inlines_ctx(&s[i + 1..i + 1 + end_rel], ctx);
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

fn parse_inline_html(s: &str, start: usize, ctx: &mut ParseCtx) -> Option<(Vec<Span>, usize)> {
    let rest = &s[start..];
    let gt = rest.find('>')?;
    let tag_inner = rest[1..gt].trim();
    if tag_inner.is_empty() || tag_inner.starts_with("http") {
        return None;
    }
    let low = tag_inner.to_ascii_lowercase();
    // Self-closing <br> / <br/>
    if low == "br" || low == "br/" || low == "br /" {
        return Some((vec![Span { hard_break: true, ..Span::plain("") }], start + gt + 1));
    }
    // <img src="..." alt="..." width="...">
    if low.starts_with("img ") || low == "img" {
        let src = extract_html_attr(tag_inner, "src")?;
        let alt = extract_html_attr(tag_inner, "alt").unwrap_or_default();
        let w = extract_html_attr(tag_inner, "width").and_then(|v| v.trim_end_matches("px").parse::<f32>().ok());
        return Some((
            vec![Span { text: decode_html_entities(&alt), image: Some((src, w)), ..Span::plain("") }],
            start + gt + 1,
        ));
    }
    // Paired tags: kbd, mark, sub, sup, b, strong, i, em, code, s, del, a
    let tag_name = low.split_whitespace().next()?.trim_end_matches('/');
    if !matches!(tag_name, "kbd" | "mark" | "sub" | "sup" | "b" | "strong" | "i" | "em" | "code" | "s" | "del" | "a") {
        return None;
    }
    let close = format!("</{tag_name}>");
    let after = &s[start + gt + 1..];
    let end_rel = after.to_ascii_lowercase().find(&close)?;
    let inner_str = &after[..end_rel];
    let next_i = start + gt + 1 + end_rel + close.len();
    let mut inner = if tag_name == "code" || tag_name == "kbd" {
        vec![Span::plain(decode_html_entities(inner_str))]
    } else {
        parse_inlines_ctx(inner_str, ctx)
    };
    let href = if tag_name == "a" { extract_html_attr(tag_inner, "href") } else { None };
    for sp in &mut inner {
        match tag_name {
            "kbd" => sp.kbd = true,
            "mark" => sp.mark = true,
            "sub" => sp.sub = true,
            "sup" => sp.sup = true,
            "b" | "strong" => sp.bold = true,
            "i" | "em" => sp.italic = true,
            "code" => sp.code = true,
            "s" | "del" => sp.strike = true,
            "a" => sp.link = href.clone(),
            _ => {}
        }
    }
    Some((inner, next_i))
}

fn extract_html_attr(tag: &str, attr: &str) -> Option<String> {
    let low = tag.to_ascii_lowercase();
    let needle = format!("{attr}=");
    let pos = low.find(&needle)?;
    let after = tag[pos + needle.len()..].trim_start();
    if let Some(q) = after.bytes().next().filter(|&b| b == b'"' || b == b'\'') {
        let rest = &after[1..];
        let end = rest.find(q as char)?;
        Some(rest[..end].to_string())
    } else {
        let end = after.find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>').unwrap_or(after.len());
        Some(after[..end].to_string())
    }
}

pub fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s.as_bytes()[i] == b'&' {
            if let Some(semi) = s[i + 1..].find(';') {
                if semi <= 12 {
                    let ent = &s[i + 1..i + 1 + semi];
                    let rep: Option<char> = match ent {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" | "rsquo" => Some('\''),
                        "lsquo" => Some('\u{2018}'),
                        "ldquo" => Some('\u{201C}'),
                        "rdquo" => Some('\u{201D}'),
                        "nbsp" => Some(' '),
                        "mdash" => Some('\u{2014}'),
                        "ndash" => Some('\u{2013}'),
                        "hellip" => Some('\u{2026}'),
                        "rarr" => Some('\u{2192}'),
                        "larr" => Some('\u{2190}'),
                        "harr" => Some('\u{2194}'),
                        "copy" => Some('\u{00A9}'),
                        "reg" => Some('\u{00AE}'),
                        "trade" => Some('\u{2122}'),
                        "times" => Some('\u{00D7}'),
                        "middot" => Some('\u{00B7}'),
                        "bull" => Some('\u{2022}'),
                        "check" => Some('\u{2713}'),
                        "cross" => Some('\u{2717}'),
                        _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                            u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                        }
                        _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                        _ => None,
                    };
                    if let Some(ch) = rep {
                        out.push(ch);
                        i = i + 2 + semi;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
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

/// Parses inline `[label](url)`, full reference `[label][id]`, collapsed `[label][]`,
/// or shortcut `[label]` when `refs` contains the reference id.
fn parse_link_or_ref<'a>(s: &'a str, open_bracket: usize, refs: &HashMap<String, String>) -> Option<(&'a str, String, usize)> {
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
    let label = &s[open_bracket + 1..cb];

    // 1) Inline `(url "title")`
    if cb + 1 < bytes.len() && bytes[cb + 1] == b'(' {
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
        if let Some(cp) = close_paren {
            let raw_url = s[cb + 2..cp].trim();
            let url = raw_url.split_whitespace().next().unwrap_or(raw_url);
            let url = url.strip_prefix('<').and_then(|u| u.strip_suffix('>')).unwrap_or(url);
            return Some((label, url.to_string(), cp + 1));
        }
    }

    // 2) Full or collapsed reference `[label][id]` / `[label][]`
    if cb + 1 < bytes.len() && bytes[cb + 1] == b'[' {
        if let Some(rel_end) = s[cb + 2..].find(']') {
            let ref_id = &s[cb + 2..cb + 2 + rel_end];
            let lookup = if ref_id.is_empty() { label } else { ref_id }.trim().to_ascii_lowercase();
            if let Some(url) = refs.get(&lookup) {
                return Some((label, url.clone(), cb + 3 + rel_end));
            }
        }
    }

    // 3) Shortcut reference `[Skia]`
    let lookup = label.trim().to_ascii_lowercase();
    if let Some(url) = refs.get(&lookup) {
        return Some((label, url.clone(), cb + 1));
    }
    None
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
pub struct CopyHit {
    pub rect: Area,
    pub code: String,
}

#[derive(Clone, Debug)]
pub struct DetailsHit {
    pub rect: Area,
    pub id: usize,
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
    kbd_bg: bool,
    mark_bg: bool,
    strike: bool,
    underline: bool,
    char_start: usize,
}

#[derive(Clone)]
enum DrawCmd {
    Rect { area: Area, radius: f32, color: Rgb, alpha: f32 },
    StrokeRect { area: Area, radius: f32, width: f32, color: Rgb, alpha: f32 },
    Check { area: Area, color: Rgb },
    Image { area: Area, pix: Arc<Pixmap> },
    Badge { area: Area, label: String, bg: Rgb, fg: Rgb },
    Run(TextRun),
    Math { x: f32, y_base: f32, color: Rgb, box_: MathBox, char_start: usize, char_len: usize },
}

impl DrawCmd {
    fn y_bounds(&self) -> (f32, f32) {
        match self {
            DrawCmd::Rect { area, .. }
            | DrawCmd::StrokeRect { area, .. }
            | DrawCmd::Check { area, .. }
            | DrawCmd::Image { area, .. }
            | DrawCmd::Badge { area, .. } => (area.y, area.y + area.h),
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
    pub max_col_w: Option<f32>,
    pub zoom: f32,
    pub total_h: f32,
    pub headings: Vec<HeadingEntry>,
    pub links: Vec<LinkHit>,
    pub checks: Vec<CheckHit>,
    pub copies: Vec<CopyHit>,
    pub details: Vec<DetailsHit>,
    pub fn_targets: HashMap<String, f32>,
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
const MARK_BG: Rgb = [0x6e, 0x56, 0x1e];

impl MdLayout {
    #[cfg(test)]
    pub fn build(blocks: &[Block], fonts: &Fonts, pane_w: f32, zoom: f32, total_lines: usize) -> Self {
        let empty_details = HashSet::new();
        Self::build_with(blocks, fonts, pane_w, Some(900.0), zoom, total_lines, None, None, &empty_details)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_with(
        blocks: &[Block],
        fonts: &Fonts,
        pane_w: f32,
        max_col_w: Option<f32>,
        zoom: f32,
        total_lines: usize,
        images: Option<&Arc<ImageStore>>,
        base_dir: Option<&Path>,
        open_details: &HashSet<usize>,
    ) -> Self {
        let zoom = zoom.clamp(0.6, 2.5);
        let (pad_x, col_w) = match max_col_w {
            None => {
                let p = (pane_w * 0.03).clamp(20.0, 32.0);
                (p, (pane_w - p * 2.0).max(180.0))
            }
            Some(cap) => {
                let p = (pane_w * 0.05).clamp(20.0, 44.0);
                (p, (pane_w - p * 2.0).clamp(180.0, cap.max(480.0) * zoom.sqrt()))
            }
        };
        let x0 = ((pane_w - col_w) / 2.0).max(pad_x);
        let top_pad = 28.0 * zoom;

        let mut b = Builder {
            fonts,
            zoom,
            y: top_pad,
            headings: Vec::new(),
            links: Vec::new(),
            checks: Vec::new(),
            copies: Vec::new(),
            details: Vec::new(),
            fn_targets: HashMap::new(),
            plain: String::new(),
            cmds: Vec::new(),
            line_y: Vec::new(),
            macros: MacroEnv::default(),
            images,
            base_dir,
            open_details,
        };
        b.layout_blocks(blocks, x0, col_w, false);
        let content_end_y = (b.y - top_pad).max(0.0);
        b.y += 48.0 * zoom;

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
            max_col_w,
            zoom,
            total_h: b.y,
            headings: b.headings,
            links: b.links,
            checks: b.checks,
            copies: b.copies,
            details: b.details,
            fn_targets: b.fn_targets,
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

    pub fn copy_at(&self, x: f32, doc_y: f32) -> Option<&str> {
        self.copies.iter().find(|c| c.rect.has(x, doc_y)).map(|c| c.code.as_str())
    }

    pub fn details_at(&self, x: f32, doc_y: f32) -> Option<usize> {
        self.details.iter().find(|d| d.rect.has(x, doc_y)).map(|d| d.id)
    }

    /// Index of the heading currently active at `scroll_y` (for TOC sidebar highlight).
    pub fn active_heading(&self, scroll_y: f32) -> Option<usize> {
        if self.headings.is_empty() {
            return None;
        }
        let probe = scroll_y + 48.0;
        let mut cur = 0;
        for (i, h) in self.headings.iter().enumerate() {
            if h.y <= probe {
                cur = i;
            } else {
                break;
            }
        }
        Some(cur)
    }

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

    pub fn find(&self, query: &str) -> Vec<FindHit> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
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

    #[allow(clippy::too_many_arguments)]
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
                DrawCmd::Image { area, pix } => {
                    let a = Area::new(pane.x + area.x, pane.y + area.y - scroll_y, area.w, area.h);
                    p.draw_pixmap(pix, a);
                }
                DrawCmd::Badge { area, label, bg, fg } => {
                    draw_badge_pill(&mut p, pane.x + area.x, pane.y + area.y - scroll_y, area.h, label, *bg, *fg);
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

                    if r.kbd_bg {
                        let ka = Area::new(sx - 4.0, sy - r.size * 0.86, r.w + 8.0, r.size * 1.20);
                        p.rect(ka, 4.0, RAISED, 1.0);
                        p.stroke_rect(ka, 4.0, 1.0, [0x58, 0x5c, 0x66], 0.9);
                    } else if r.code_bg {
                        p.rect(Area::new(sx - 3.5, sy - r.size * 0.84, r.w + 7.0, r.size * 1.16), 4.0, INLINE_CODE_BG, 1.0);
                    } else if r.mark_bg {
                        p.rect(Area::new(sx - 2.0, sy - r.size * 0.84, r.w + 4.0, r.size * 1.16), 3.0, MARK_BG, 0.9);
                    }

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

    /// Compute clean vertical page breaks that avoid slicing text lines, math formulas, or images in half.
    pub fn compute_page_breaks(&self, page_h: f32) -> Vec<f32> {
        let mut breaks = vec![0.0f32];
        let mut y = 0.0f32;
        while y + page_h < self.total_h - 4.0 {
            let mut cut = y + page_h;
            for cmd in &self.cmds {
                if matches!(cmd, DrawCmd::Rect { .. } | DrawCmd::StrokeRect { .. }) {
                    continue;
                }
                let (c0, c1) = cmd.y_bounds();
                if c0 < cut && c1 > cut && c0 > y + page_h * 0.28 {
                    cut = cut.min((c0 - 3.0).max(y + 40.0));
                }
            }
            if cut <= y + 20.0 {
                cut = y + page_h;
            }
            breaks.push(cut);
            y = cut;
        }
        breaks.push(self.total_h);
        breaks
    }

    /// Render a white-paper print slice `[y_start, y_start + clip.h]` onto `p` and return
    /// `(invisible_pdf_text_ops, uri_links)` in PDF page user-space (origin bottom-left).
    pub fn draw_print_slice(
        &self,
        p: &mut Painter,
        clip: Area,
        y_start: f32,
        page_h: f32,
    ) -> (String, Vec<(f64, f64, f64, f64, String)>) {
        use std::fmt::Write as _;
        let y_end = y_start + clip.h;
        let map_c = crate::md_pdf::print_color;
        let mut pdf_text = String::new();

        for cmd in &self.cmds {
            let (c0, c1) = cmd.y_bounds();
            if c1 < y_start || c0 > y_end {
                continue;
            }
            match cmd {
                DrawCmd::Rect { area, radius, color, alpha } => {
                    let top = area.y.max(y_start);
                    let bot = (area.y + area.h).min(y_end);
                    if bot > top {
                        let a = Area::new(clip.x + area.x, clip.y + top - y_start, area.w, bot - top);
                        p.rect(a, *radius, map_c(*color), *alpha);
                    }
                }
                DrawCmd::StrokeRect { area, radius, width, color, alpha } => {
                    let top = area.y.max(y_start);
                    let bot = (area.y + area.h).min(y_end);
                    if bot > top {
                        let a = Area::new(clip.x + area.x, clip.y + top - y_start, area.w, bot - top);
                        p.stroke_rect(a, *radius, *width, map_c(*color), *alpha);
                    }
                }
                DrawCmd::Check { area, color } => {
                    if area.y >= y_start - 1.0 && area.y + area.h <= y_end + 1.0 {
                        let a = Area::new(clip.x + area.x, clip.y + area.y - y_start, area.w, area.h);
                        p.check(a, map_c(*color));
                    }
                }
                DrawCmd::Image { area, pix } => {
                    let a = Area::new(clip.x + area.x, clip.y + area.y - y_start, area.w, area.h);
                    p.draw_pixmap(pix, a);
                }
                DrawCmd::Badge { area, label, bg, fg } => {
                    if area.y >= y_start - 1.0 && area.y + area.h <= y_end + 1.0 {
                        draw_badge_pill(p, clip.x + area.x, clip.y + area.y - y_start, area.h, label, *bg, *fg);
                    }
                }
                DrawCmd::Math { x, y_base, color, box_, .. } => {
                    let sx = clip.x + *x;
                    let sy = clip.y + *y_base - y_start;
                    box_.draw(p, sx, sy, map_c(*color));
                }
                DrawCmd::Run(r) => {
                    if c0 < y_start - 2.0 || c1 > y_end + 2.0 {
                        continue;
                    }
                    let sx = clip.x + r.x;
                    let sy = clip.y + r.y_base - y_start;
                    let col = map_c(r.color);
                    if r.kbd_bg {
                        let ka = Area::new(sx - 4.0, sy - r.size * 0.86, r.w + 8.0, r.size * 1.20);
                        p.rect(ka, 4.0, [240, 242, 246], 1.0);
                        p.stroke_rect(ka, 4.0, 0.9, [196, 202, 212], 1.0);
                    } else if r.code_bg {
                        p.rect(Area::new(sx - 3.5, sy - r.size * 0.84, r.w + 7.0, r.size * 1.16), 4.0, [238, 241, 246], 1.0);
                    } else if r.mark_bg {
                        p.rect(Area::new(sx - 2.0, sy - r.size * 0.84, r.w + 4.0, r.size * 1.16), 3.0, [255, 240, 178], 1.0);
                    }
                    p.text_styled(r.style, &r.text, sx, sy, r.size, col);
                    if r.underline {
                        p.rect(Area::new(sx, sy + 2.0, r.w, 0.9), 0.0, col, 0.65);
                    }
                    if r.strike {
                        p.rect(Area::new(sx, sy - r.size * 0.30, r.w, 1.0), 0.0, col, 0.80);
                    }
                    // Emit invisible searchable PDF text at the exact baseline
                    let pdf_y = (page_h - sy) as f64;
                    let mut esc = String::with_capacity(r.text.len() + 2);
                    esc.push('(');
                    for ch in r.text.chars() {
                        match ch {
                            '\\' => esc.push_str("\\\\"),
                            '(' => esc.push_str("\\("),
                            ')' => esc.push_str("\\)"),
                            c if (c as u32) >= 0x20 && (c as u32) <= 0x7E => esc.push(c),
                            _ => esc.push(' '),
                        }
                    }
                    esc.push(')');
                    let _ = writeln!(pdf_text, "BT /F1 {:.2} Tf 1 0 0 1 {:.2} {:.2} Tm {esc} Tj ET", r.size, sx, pdf_y);
                }
            }
        }

        // Collect clickable URI links falling within this page slice
        let mut uri_links = Vec::new();
        for l in &self.links {
            if !l.target.starts_with("http://") && !l.target.starts_with("https://") && !l.target.starts_with("mailto:") {
                continue;
            }
            if l.rect.y + l.rect.h < y_start || l.rect.y > y_end {
                continue;
            }
            let x0 = (clip.x + l.rect.x) as f64;
            let x1 = (clip.x + l.rect.x + l.rect.w) as f64;
            let top = clip.y + (l.rect.y - y_start).max(0.0);
            let bot = clip.y + (l.rect.y + l.rect.h - y_start).min(clip.h);
            let y0 = (page_h - bot).max(0.0) as f64;
            let y1 = (page_h - top).min(page_h) as f64;
            if y1 > y0 && x1 > x0 {
                uri_links.push((x0, y0, x1, y1, l.target.clone()));
            }
        }
        (pdf_text, uri_links)
    }
}

struct Builder<'a> {
    fonts: &'a Fonts,
    zoom: f32,
    y: f32,
    headings: Vec<HeadingEntry>,
    links: Vec<LinkHit>,
    checks: Vec<CheckHit>,
    copies: Vec<CopyHit>,
    details: Vec<DetailsHit>,
    fn_targets: HashMap<String, f32>,
    plain: String,
    cmds: Vec<DrawCmd>,
    line_y: Vec<(usize, f32)>,
    macros: MacroEnv,
    images: Option<&'a Arc<ImageStore>>,
    base_dir: Option<&'a Path>,
    open_details: &'a HashSet<usize>,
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
                Block::Frontmatter { fields, line_idx } => {
                    self.note_line(*line_idx);
                    let fsz = 12.2 * self.zoom;
                    let pad = 10.0 * self.zoom;
                    let row_h = fsz * 1.55;
                    let box_h = pad * 2.0 + fields.len() as f32 * row_h;
                    let card = Area::new(x0, self.y, max_w, box_h);
                    self.cmds.push(DrawCmd::Rect { area: card, radius: 7.0, color: CODE_BG, alpha: 0.85 });
                    self.cmds.push(DrawCmd::StrokeRect { area: card, radius: 7.0, width: 1.0, color: RULE_COL, alpha: 0.8 });
                    let mut cy = self.y + pad + fsz * 0.92;
                    for (k, v) in fields {
                        let key_s = format!("{k}: ");
                        let kw = self.fonts.width_styled(Style::Bold, &key_s, fsz);
                        let st = self.plain.len();
                        self.cmds.push(DrawCmd::Run(TextRun {
                            x: x0 + pad,
                            y_base: cy,
                            w: kw,
                            h: fsz,
                            size: fsz,
                            style: Style::Bold,
                            color: DIM,
                            text: key_s,
                            code_bg: false,
                            kbd_bg: false,
                            mark_bg: false,
                            strike: false,
                            underline: false,
                            char_start: st,
                        }));
                        let vt = self.fonts.elide(v, fsz, (max_w - pad * 2.0 - kw).max(40.0));
                        let vw = self.fonts.width(&vt, fsz);
                        self.cmds.push(DrawCmd::Run(TextRun {
                            x: x0 + pad + kw,
                            y_base: cy,
                            w: vw,
                            h: fsz,
                            size: fsz,
                            style: Style::Regular,
                            color: TEXT,
                            text: vt,
                            code_bg: false,
                            kbd_bg: false,
                            mark_bg: false,
                            strike: false,
                            underline: false,
                            char_start: st,
                        }));
                        cy += row_h;
                    }
                    self.y += box_h + sz * 0.85;
                }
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
                Block::Paragraph { spans, center, line_idx } => {
                    self.note_line(*line_idx);
                    let ink = if in_quote { QUOTE_INK } else { BODY_INK };
                    let spans_use: Vec<Span> = if in_quote {
                        spans.iter().map(|s| Span { italic: true, ..s.clone() }).collect()
                    } else {
                        spans.clone()
                    };
                    let align = if *center { Align::Center } else { Align::Left };
                    self.layout_spans_aligned(&spans_use, x0, max_w, sz, sz * 1.58, ink, align);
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
                Block::Mermaid { code, line_idx } => {
                    self.note_line(*line_idx);
                    if let Some((dw, dh, pix)) = render_mermaid(code, self.fonts, max_w) {
                        let ox = x0 + ((max_w - dw) * 0.5).max(0.0);
                        self.cmds.push(DrawCmd::Image {
                            area: Area::new(ox, self.y, dw, dh),
                            pix: Arc::new(pix),
                        });
                        self.y += dh + sz * 0.80;
                    } else {
                        self.layout_code_block("mermaid", code, x0, max_w);
                    }
                }
                Block::CodeBlock { lang, code, line_idx } => {
                    self.note_line(*line_idx);
                    self.layout_code_block(lang, code, x0, max_w);
                }
                Block::MathBlock { tex, line_idx } => {
                    self.note_line(*line_idx);
                    let math_sz = 18.5 * self.zoom;
                    let pad_x = 18.0 * self.zoom;
                    let pad_y = 14.0 * self.zoom;
                    let mut mb = math::layout_math_with_macros(tex, self.fonts, math_sz, true, &mut self.macros);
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
                    self.cmds.push(DrawCmd::Math { x: ox, y_base: baseline, color: HEADING_INK, box_: mb, char_start, char_len });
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
                            kbd_bg: false,
                            mark_bg: false,
                            strike: false,
                            underline: false,
                            char_start: t_start,
                        }));
                    }
                    self.y += box_h + sz * 0.78;
                }
                Block::Callout { kind, title, blocks: inner, line_idx } => {
                    self.note_line(*line_idx);
                    let col = kind.color();
                    let start_y = self.y;
                    let pad = 12.0 * self.zoom;
                    let inset = 16.0 * self.zoom;
                    let bg_idx = self.cmds.len();
                    self.cmds.push(DrawCmd::Rect { area: Area::new(x0, start_y, max_w, 1.0), radius: 7.0, color: col, alpha: 0.10 });
                    self.y += pad;
                    let hdr_sz = sz * 0.96;
                    let st = self.plain.len();
                    let tw = self.fonts.width_styled(Style::Bold, title, hdr_sz);
                    self.cmds.push(DrawCmd::Run(TextRun {
                        x: x0 + inset,
                        y_base: self.y + hdr_sz * 0.92,
                        w: tw,
                        h: hdr_sz,
                        size: hdr_sz,
                        style: Style::Bold,
                        color: col,
                        text: title.clone(),
                        code_bg: false,
                        kbd_bg: false,
                        mark_bg: false,
                        strike: false,
                        underline: false,
                        char_start: st,
                    }));
                    self.y += hdr_sz * 1.50;
                    self.layout_blocks(inner, x0 + inset, (max_w - inset - pad).max(100.0), false);
                    let end_y = (self.y - sz * 0.35 + pad * 0.6).max(start_y + sz * 2.4);
                    let h = end_y - start_y;
                    if let DrawCmd::Rect { area, .. } = &mut self.cmds[bg_idx] {
                        area.h = h;
                    }
                    self.cmds.push(DrawCmd::Rect { area: Area::new(x0, start_y, 3.5, h), radius: 1.8, color: col, alpha: 0.95 });
                    self.y = end_y + sz * 0.72;
                }
                Block::Details { summary, blocks: inner, id, line_idx } => {
                    self.note_line(*line_idx);
                    let open = self.open_details.contains(id);
                    let start_y = self.y;
                    let hdr_h = sz * 2.1;
                    let bg_idx = self.cmds.len();
                    self.cmds.push(DrawCmd::Rect { area: Area::new(x0, start_y, max_w, hdr_h), radius: 7.0, color: CODE_BG, alpha: 0.85 });
                    let arrow = if open { "▾ " } else { "▸ " };
                    let label = format!("{arrow}{summary}");
                    let lw = self.fonts.width_styled(Style::Bold, &label, sz * 0.96);
                    let st = self.plain.len();
                    self.cmds.push(DrawCmd::Run(TextRun {
                        x: x0 + 12.0 * self.zoom,
                        y_base: start_y + hdr_h * 0.5 + sz * 0.34,
                        w: lw,
                        h: sz,
                        size: sz * 0.96,
                        style: Style::Bold,
                        color: HEADING_INK,
                        text: label,
                        code_bg: false,
                        kbd_bg: false,
                        mark_bg: false,
                        strike: false,
                        underline: false,
                        char_start: st,
                    }));
                    self.details.push(DetailsHit { rect: Area::new(x0, start_y, max_w, hdr_h), id: *id });
                    self.y = start_y + hdr_h;
                    if open && !inner.is_empty() {
                        self.y += 8.0 * self.zoom;
                        self.layout_blocks(inner, x0 + 14.0 * self.zoom, (max_w - 28.0 * self.zoom).max(100.0), false);
                        self.y += 4.0 * self.zoom;
                    }
                    let total_h = self.y - start_y;
                    if let DrawCmd::Rect { area, .. } = &mut self.cmds[bg_idx] {
                        area.h = total_h;
                    }
                    self.cmds.push(DrawCmd::StrokeRect {
                        area: Area::new(x0, start_y, max_w, total_h),
                        radius: 7.0,
                        width: 1.0,
                        color: RULE_COL,
                        alpha: 0.9,
                    });
                    self.y += sz * 0.72;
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
                                kbd_bg: false,
                                mark_bg: false,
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
                Block::DefList { term, defs, line_idx } => {
                    self.note_line(*line_idx);
                    let bold_term: Vec<Span> = term.iter().map(|s| Span { bold: true, ..s.clone() }).collect();
                    self.layout_spans(&bold_term, x0, max_w, sz, sz * 1.45, HEADING_INK);
                    self.y += 2.0 * self.zoom;
                    for def in defs {
                        self.layout_spans(def, x0 + 20.0 * self.zoom, (max_w - 20.0 * self.zoom).max(100.0), sz * 0.96, sz * 1.50, QUOTE_INK);
                        self.y += sz * 0.25;
                    }
                    self.y += sz * 0.45;
                    self.plain.push('\n');
                }
                Block::Table { headers, aligns, rows, line_idx } => {
                    self.note_line(*line_idx);
                    self.layout_table(headers, aligns, rows, x0, max_w);
                    self.y += sz * 0.80;
                }
                Block::Footnotes { items, line_idx } => {
                    self.note_line(*line_idx);
                    self.y += sz * 0.6;
                    self.cmds.push(DrawCmd::Rect { area: Area::new(x0, self.y, max_w, 1.0), radius: 0.0, color: RULE_COL, alpha: 1.0 });
                    self.y += sz * 0.8;
                    let fsz = sz * 0.86;
                    for (id, num, spans) in items {
                        self.fn_targets.insert(format!("fn-{id}"), (self.y - 16.0).max(0.0));
                        let lbl = format!("{num}.");
                        let lw = self.fonts.width(&lbl, fsz);
                        let st = self.plain.len();
                        self.cmds.push(DrawCmd::Run(TextRun {
                            x: x0,
                            y_base: self.y + fsz * 0.95,
                            w: lw,
                            h: fsz,
                            size: fsz,
                            style: Style::Bold,
                            color: ACCENT,
                            text: lbl,
                            code_bg: false,
                            kbd_bg: false,
                            mark_bg: false,
                            strike: false,
                            underline: false,
                            char_start: st,
                        }));
                        self.layout_spans(spans, x0 + lw + 8.0 * self.zoom, (max_w - lw - 12.0 * self.zoom).max(80.0), fsz, fsz * 1.48, DIM);
                        self.y += fsz * 0.35;
                        self.plain.push('\n');
                    }
                }
            }
        }
    }

    fn layout_code_block(&mut self, lang: &str, code: &str, x0: f32, max_w: f32) {
        let sz = self.base_size();
        let code_sz = 13.4 * self.zoom;
        let lh = code_sz * 1.48;
        let pad_x = 14.0 * self.zoom;
        let pad_y = 12.0 * self.zoom;
        let hdr_h = 24.0 * self.zoom;
        let inner_w = (max_w - pad_x * 2.0).max(80.0);

        let highlighted = highlight_code(lang, code);
        let mut wrapped: Vec<Vec<(String, Rgb)>> = Vec::new();
        for toks in highlighted {
            if toks.is_empty() {
                wrapped.push(Vec::new());
                continue;
            }
            let mut cur_line: Vec<(String, Rgb)> = Vec::new();
            let mut cw = 0.0f32;
            for (text, col) in toks {
                let mut seg = String::new();
                for ch in text.chars() {
                    let adv = self.fonts.char_width(Style::Mono, ch, code_sz);
                    if cw + adv > inner_w && (!cur_line.is_empty() || !seg.is_empty()) {
                        if !seg.is_empty() {
                            cur_line.push((std::mem::take(&mut seg), col));
                        }
                        wrapped.push(std::mem::take(&mut cur_line));
                        cw = 0.0;
                    }
                    seg.push(ch);
                    cw += adv;
                }
                if !seg.is_empty() {
                    cur_line.push((seg, col));
                }
            }
            wrapped.push(cur_line);
        }
        if wrapped.is_empty() {
            wrapped.push(Vec::new());
        }

        let box_h = hdr_h + pad_y * 1.6 + wrapped.len() as f32 * lh;
        let card = Area::new(x0, self.y, max_w, box_h);
        self.cmds.push(DrawCmd::Rect { area: card, radius: 7.0, color: CODE_BG, alpha: 1.0 });
        self.cmds.push(DrawCmd::StrokeRect { area: card, radius: 7.0, width: 1.0, color: RULE_COL, alpha: 0.9 });
        // Subtle header strip with language label + one-click Copy button
        let l_sz = 10.6 * self.zoom;
        if !lang.is_empty() {
            let lw = self.fonts.width_styled(Style::Mono, lang, l_sz);
            let st = self.plain.len();
            self.cmds.push(DrawCmd::Run(TextRun {
                x: x0 + pad_x,
                y_base: self.y + hdr_h * 0.5 + l_sz * 0.36,
                w: lw,
                h: l_sz,
                size: l_sz,
                style: Style::Mono,
                color: DIM,
                text: lang.to_string(),
                code_bg: false,
                kbd_bg: false,
                mark_bg: false,
                strike: false,
                underline: false,
                char_start: st,
            }));
        }
        let copy_w = 46.0 * self.zoom;
        let copy_h = 18.0 * self.zoom;
        let copy_a = Area::new(x0 + max_w - copy_w - 8.0 * self.zoom, self.y + (hdr_h - copy_h) * 0.5 + 1.0, copy_w, copy_h);
        self.cmds.push(DrawCmd::Rect { area: copy_a, radius: 4.0, color: BAR, alpha: 0.95 });
        let cw = self.fonts.width("Copy", l_sz);
        let st = self.plain.len();
        self.cmds.push(DrawCmd::Run(TextRun {
            x: copy_a.x + (copy_a.w - cw) * 0.5,
            y_base: copy_a.y + copy_a.h * 0.5 + l_sz * 0.35,
            w: cw,
            h: l_sz,
            size: l_sz,
            style: Style::Regular,
            color: DIM,
            text: "Copy".into(),
            code_bg: false,
            kbd_bg: false,
            mark_bg: false,
            strike: false,
            underline: false,
            char_start: st,
        }));
        self.copies.push(CopyHit { rect: copy_a, code: code.to_string() });
        self.cmds.push(DrawCmd::Rect {
            area: Area::new(x0 + 1.0, self.y + hdr_h, max_w - 2.0, 1.0),
            radius: 0.0,
            color: RULE_COL,
            alpha: 0.6,
        });

        let mut cy = self.y + hdr_h + pad_y * 0.8 + code_sz * 0.95;
        for line in wrapped {
            let mut cx = x0 + pad_x;
            for (tok, col) in line {
                let start = self.plain.len();
                self.plain.push_str(&tok);
                let w = self.fonts.width_styled(Style::Mono, &tok, code_sz);
                self.cmds.push(DrawCmd::Run(TextRun {
                    x: cx,
                    y_base: cy,
                    w,
                    h: code_sz,
                    size: code_sz,
                    style: Style::Mono,
                    color: col,
                    text: tok,
                    code_bg: false,
                    kbd_bg: false,
                    mark_bg: false,
                    strike: false,
                    underline: false,
                    char_start: start,
                }));
                cx += w;
            }
            self.plain.push('\n');
            cy += lh;
        }
        self.y += box_h + sz * 0.75;
    }

    fn layout_table(&mut self, headers: &[Vec<Span>], aligns: &[Align], rows: &[Vec<Vec<Span>>], x0: f32, max_w: f32) {
        let ncols = aligns.len().max(1);
        let t_sz = self.base_size() * 0.90;
        let pad_x = 10.0 * self.zoom;
        let pad_y = 8.0 * self.zoom;

        // Content-weighted column widths (narrow status/ID cols stay compact, wide text cols get room)
        let mut nat_w = vec![64.0 * self.zoom; ncols];
        for (ci, cell) in headers.iter().enumerate().take(ncols) {
            let w = self.fonts.width_styled(Style::Bold, &plain_text(cell), t_sz) + pad_x * 2.4;
            nat_w[ci] = nat_w[ci].max(w);
        }
        for row in rows {
            for (ci, cell) in row.iter().enumerate().take(ncols) {
                let w = self.fonts.width(&plain_text(cell), t_sz) + pad_x * 2.4;
                nat_w[ci] = nat_w[ci].max(w.min(max_w * 0.55));
            }
        }
        let sum_w: f32 = nat_w.iter().sum::<f32>().max(1.0);
        let col_ws: Vec<f32> = nat_w.iter().map(|&w| (w / sum_w) * max_w).collect();
        let mut col_xs = Vec::with_capacity(ncols);
        let mut acc_x = x0;
        for &cw in &col_ws {
            col_xs.push(acc_x);
            acc_x += cw;
        }

        let start_y = self.y;
        let mut all_rows: Vec<(bool, &[Vec<Span>])> = Vec::with_capacity(1 + rows.len());
        all_rows.push((true, headers));
        for r in rows {
            all_rows.push((false, r));
        }

        for (ri, (is_hdr, cells)) in all_rows.iter().enumerate() {
            let ry = self.y;
            let bg = if *is_hdr {
                TABLE_HDR_BG
            } else if ri % 2 == 0 {
                TABLE_ALT_BG
            } else {
                CANVAS
            };
            let rect_idx = self.cmds.len();
            self.cmds.push(DrawCmd::Rect { area: Area::new(x0, ry, max_w, 1.0), radius: 0.0, color: bg, alpha: 1.0 });

            let mut max_bottom = ry + pad_y + t_sz * 1.35;
            for (ci, cell) in cells.iter().enumerate().take(ncols) {
                let cx = col_xs[ci] + pad_x;
                let cw = (col_ws[ci] - pad_x * 2.0).max(24.0);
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
            self.cmds.push(DrawCmd::Rect { area: Area::new(x0, ry + row_h, max_w, 1.0), radius: 0.0, color: RULE_COL, alpha: 0.9 });
            self.y = ry + row_h;
        }
        let total_h = self.y - start_y;
        for &cx in col_xs.iter().skip(1) {
            self.cmds.push(DrawCmd::Rect { area: Area::new(cx, start_y, 1.0, total_h), radius: 0.0, color: RULE_COL, alpha: 0.75 });
        }
        self.cmds.push(DrawCmd::StrokeRect { area: Area::new(x0, start_y, max_w, total_h), radius: 5.0, width: 1.0, color: RULE_COL, alpha: 1.0 });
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
        enum PieceKind {
            Text,
            Break,
            Math(MathBox),
            Img { w: f32, h: f32, pix: Arc<Pixmap> },
            Badge { w: f32, h: f32, label: String },
        }
        struct Piece<'a> {
            text: &'a str,
            span: &'a Span,
            span_idx: usize,
            style: Style,
            sz: f32,
            w: f32,
            is_space: bool,
            kind: PieceKind,
        }
        let pill_pad = |sp: &Span| -> f32 {
            if sp.kbd {
                4.0
            } else if sp.code {
                3.5
            } else {
                0.0
            }
        };

        let mut pieces = Vec::new();
        for (span_idx, sp) in spans.iter().enumerate() {
            if sp.hard_break {
                pieces.push(Piece {
                    text: "",
                    span: sp,
                    span_idx,
                    style: Style::Regular,
                    sz: size,
                    w: 0.0,
                    is_space: false,
                    kind: PieceKind::Break,
                });
                continue;
            }
            if let Some((img_src, req_w)) = &sp.image {
                let state = self.images.map(|st| st.get(img_src, self.base_dir, self.fonts)).unwrap_or(ImgState::Failed);
                match state {
                    ImgState::Ready(img) => {
                        let nat_w = req_w.unwrap_or(img.logical_w) * self.zoom;
                        let nat_h = if let Some(rw) = req_w {
                            (rw * (img.logical_h / img.logical_w.max(1.0))) * self.zoom
                        } else {
                            img.logical_h * self.zoom
                        };
                        let scale = if nat_w > max_w && nat_w > 1.0 { max_w / nat_w } else { 1.0 };
                        let (dw, dh) = ((nat_w * scale).max(8.0), (nat_h * scale).max(8.0));
                        pieces.push(Piece {
                            text: &sp.text,
                            span: sp,
                            span_idx,
                            style: Style::Regular,
                            sz: size,
                            w: dw + 4.0,
                            is_space: false,
                            kind: PieceKind::Img { w: dw, h: dh, pix: Arc::clone(&img.pix) },
                        });
                    }
                    ImgState::Loading | ImgState::Failed => {
                        let lbl = if sp.text.trim().is_empty() {
                            img_src.rsplit('/').next().unwrap_or(img_src).to_string()
                        } else {
                            sp.text.clone()
                        };
                        let h = (size * 1.28).clamp(18.0, 26.0);
                        let fs = (h * 0.58).clamp(9.5, 13.0);
                        let w = (self.fonts.width(&lbl, fs) + 16.0).max(28.0);
                        pieces.push(Piece {
                            text: &sp.text,
                            span: sp,
                            span_idx,
                            style: Style::Regular,
                            sz: size,
                            w: w + 4.0,
                            is_space: false,
                            kind: PieceKind::Badge { w, h, label: lbl },
                        });
                    }
                }
                continue;
            }
            if sp.math {
                let mut mb = math::layout_math_with_macros(&sp.text, self.fonts, size * 1.04, false, &mut self.macros);
                if mb.w > max_w && mb.w > 1.0 {
                    mb.scale(max_w / mb.w);
                }
                let w = mb.w + 3.0;
                pieces.push(Piece {
                    text: &sp.text,
                    span: sp,
                    span_idx,
                    style: Style::Math,
                    sz: size * 1.04,
                    w,
                    is_space: false,
                    kind: PieceKind::Math(mb),
                });
                continue;
            }
            let style = sp.style();
            let sz = if sp.sub || sp.sup {
                size * 0.74
            } else if sp.code || sp.kbd {
                size * 0.88
            } else {
                size
            };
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
                pieces.push(Piece { text: tok, span: sp, span_idx, style, sz, w, is_space: is_sp, kind: PieceKind::Text });
            }
        }

        // Greedy word wrap into visual lines
        let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
        let mut line_ws: Vec<f32> = vec![0.0];
        for (pi, pc) in pieces.iter().enumerate() {
            if matches!(pc.kind, PieceKind::Break) {
                lines.push(Vec::new());
                line_ws.push(0.0);
                continue;
            }
            let cur_w = *line_ws.last().unwrap();
            let cur_empty = lines.last().unwrap().is_empty();
            let pad = pill_pad(pc.span);
            if pc.is_space && cur_empty {
                let prev_same_pill = pad > 0.0
                    && lines.len() >= 2
                    && lines[lines.len() - 2]
                        .last()
                        .is_some_and(|&prev| pieces[prev].span_idx == pc.span_idx);
                if pad == 0.0 || prev_same_pill {
                    continue;
                }
            }
            let same_pill = pad > 0.0
                && lines
                    .last()
                    .unwrap()
                    .last()
                    .is_some_and(|&prev| pieces[prev].span_idx == pc.span_idx);
            let extra = if pad > 0.0 && !same_pill { pad * 2.0 } else { 0.0 };
            if !cur_empty && cur_w + pc.w + extra > max_w && !pc.is_space {
                lines.push(Vec::new());
                line_ws.push(0.0);
                lines.last_mut().unwrap().push(pi);
                *line_ws.last_mut().unwrap() += pc.w + pad * 2.0;
            } else {
                lines.last_mut().unwrap().push(pi);
                *line_ws.last_mut().unwrap() += pc.w + extra;
            }
        }

        let default_asc = size * 0.96;
        let default_desc = (line_h - default_asc).max(size * 0.32);
        let total_lines = lines.len();
        for li in 0..total_lines {
            let line_pcs = &lines[li];
            let next_first_span = lines
                .get(li + 1)
                .and_then(|nxt| nxt.first())
                .map(|&pi| pieces[pi].span_idx);
            let mut end = line_pcs.len();
            while end > 0 {
                let pc = &pieces[line_pcs[end - 1]];
                if !pc.is_space {
                    break;
                }
                if pill_pad(pc.span) > 0.0 && next_first_span != Some(pc.span_idx) {
                    break;
                }
                end -= 1;
            }
            let slice = &line_pcs[..end];
            if slice.is_empty() && li > 0 {
                continue;
            }
            let mut line_asc = default_asc;
            let mut line_desc = default_desc;
            for &pi in slice {
                match &pieces[pi].kind {
                    PieceKind::Math(mb) => {
                        line_asc = line_asc.max(mb.ascent + size * 0.14);
                        line_desc = line_desc.max(mb.descent + size * 0.18);
                    }
                    PieceKind::Img { h, .. } => {
                        line_asc = line_asc.max(*h + 2.0);
                    }
                    PieceKind::Badge { h, .. } => {
                        line_asc = line_asc.max(*h + 2.0);
                    }
                    _ => {}
                }
            }
            let mut used_w = 0.0f32;
            for (i, &pi) in slice.iter().enumerate() {
                let pc = &pieces[pi];
                used_w += pc.w;
                let pad = pill_pad(pc.span);
                if pad > 0.0 && (i == 0 || pieces[slice[i - 1]].span_idx != pc.span_idx) {
                    used_w += pad * 2.0;
                }
            }
            let mut cx = match align {
                Align::Left => x0,
                Align::Center => x0 + ((max_w - used_w) / 2.0).max(0.0),
                Align::Right => x0 + (max_w - used_w).max(0.0),
            };
            let y_base = self.y + line_asc;

            let mut k = 0;
            while k < slice.len() {
                let first = &pieces[slice[k]];
                match &first.kind {
                    PieceKind::Img { w, h, pix } => {
                        let iy = y_base - *h + size * 0.18;
                        let area = Area::new(cx, iy, *w, *h);
                        self.cmds.push(DrawCmd::Image { area, pix: pix.clone() });
                        if let Some(url) = &first.span.link {
                            self.links.push(LinkHit { rect: area, target: url.clone() });
                        }
                        cx += first.w;
                        k += 1;
                        continue;
                    }
                    PieceKind::Badge { w, h, label } => {
                        let iy = y_base - *h + size * 0.18;
                        let area = Area::new(cx, iy, *w, *h);
                        let fg = if first.span.link.is_some() { ACCENT } else { TEXT };
                        self.cmds.push(DrawCmd::Badge { area, label: label.clone(), bg: RAISED, fg });
                        if let Some(url) = &first.span.link {
                            self.links.push(LinkHit { rect: area, target: url.clone() });
                        }
                        cx += first.w;
                        k += 1;
                        continue;
                    }
                    PieceKind::Math(mb) => {
                        let char_start = self.plain.len();
                        self.plain.push_str(first.text);
                        let char_len = first.text.len();
                        let col = if first.span.link.is_some() { ACCENT } else { HEADING_INK };
                        self.cmds.push(DrawCmd::Math { x: cx + 1.5, y_base, color: col, box_: mb.clone(), char_start, char_len });
                        cx += first.w;
                        k += 1;
                        continue;
                    }
                    PieceKind::Break => {
                        k += 1;
                        continue;
                    }
                    PieceKind::Text => {}
                }

                let mut text = String::from(first.text);
                let mut w = first.w;
                let mut m = k + 1;
                while m < slice.len() {
                    let nxt = &pieces[slice[m]];
                    let same_pill = (first.span.code || first.span.kbd) && nxt.span_idx == first.span_idx;
                    let merge_plain = !first.span.code
                        && !first.span.kbd
                        && nxt.style == first.style
                        && nxt.span.code == first.span.code
                        && nxt.span.kbd == first.span.kbd
                        && nxt.span.mark == first.span.mark
                        && nxt.span.sub == first.span.sub
                        && nxt.span.sup == first.span.sup
                        && nxt.span.strike == first.span.strike
                        && nxt.span.link == first.span.link;
                    if matches!(nxt.kind, PieceKind::Text) && (same_pill || merge_plain) {
                        text.push_str(nxt.text);
                        w += nxt.w;
                        m += 1;
                    } else {
                        break;
                    }
                }
                let pad_pill = pill_pad(first.span);
                cx += pad_pill;
                let color = if first.span.link.is_some() {
                    ACCENT
                } else if first.span.code || first.span.kbd {
                    CODE_INK
                } else {
                    default_ink
                };
                let y_off = if first.span.sup {
                    -size * 0.34
                } else if first.span.sub {
                    size * 0.20
                } else {
                    0.0
                };
                let char_start = self.plain.len();
                self.plain.push_str(&text);
                if let Some(url) = &first.span.link {
                    self.links.push(LinkHit {
                        rect: Area::new(cx, y_base + y_off - first.sz * 0.9, w, first.sz * 1.25),
                        target: url.clone(),
                    });
                }
                self.cmds.push(DrawCmd::Run(TextRun {
                    x: cx,
                    y_base: y_base + y_off,
                    w,
                    h: first.sz,
                    size: first.sz,
                    style: first.style,
                    color,
                    text,
                    code_bg: first.span.code,
                    kbd_bg: first.span.kbd,
                    mark_bg: first.span.mark,
                    strike: first.span.strike,
                    underline: first.span.link.is_some() && !first.span.sup,
                    char_start,
                }));
                cx += w + pad_pill;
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
    fn parses_full_gfm_extensions_refs_callouts_footnotes_details_html_and_mermaid() {
        let src = "\
---
title: Spec Test
tags: rust, markdown
---
<!-- hidden comment -->

Heading One
===========

See [Skia] and [![Badge][b]][u] with <kbd>Ctrl+S</kbd>, <mark>hi</mark>, H<sub>2</sub>O, x<sup>2</sup> &mdash; and footnote[^1].

> [!TIP]
> Fast native rendering!

<details>
<summary>Click to expand</summary>

Hidden detail body.

</details>

```mermaid
flowchart LR
A[Input] --> B[Output]
```

Term
: Definition text

[Skia]: https://skia.org/
[b]: https://img.shields.io/badge/test-ok-green.svg
[u]: https://example.com
[^1]: Footnote explanation.
";
        let blocks = parse(src);
        assert!(blocks.iter().any(|b| matches!(b, Block::Frontmatter { fields, .. } if fields.len() == 2)));
        assert!(blocks.iter().any(|b| matches!(b, Block::Heading { level: 1, plain, .. } if plain == "Heading One")));
        assert!(blocks.iter().any(|b| matches!(b, Block::Callout { kind: CalloutKind::Tip, .. })));
        assert!(blocks.iter().any(|b| matches!(b, Block::Details { summary, .. } if summary == "Click to expand")));
        assert!(blocks.iter().any(|b| matches!(b, Block::Mermaid { .. })));
        assert!(blocks.iter().any(|b| matches!(b, Block::DefList { .. })));
        assert!(blocks.iter().any(|b| matches!(b, Block::Footnotes { items, .. } if items.len() == 1)));
        // Verify comment was stripped and reference link + linked badge resolved
        let para = blocks.iter().find_map(|b| match b {
            Block::Paragraph { spans, .. } => Some(spans),
            _ => None,
        }).unwrap();
        assert!(!plain_text(para).contains("hidden comment"));
        assert!(para.iter().any(|s| s.text == "Skia" && s.link.as_deref() == Some("https://skia.org/")));
        assert!(para.iter().any(|s| s.image.is_some() && s.link.as_deref() == Some("https://example.com")));
        assert!(para.iter().any(|s| s.kbd && s.text == "Ctrl+S"));
        assert!(para.iter().any(|s| s.mark && s.text == "hi"));
        assert!(para.iter().any(|s| s.sub && s.text == "2"));
        assert!(para.iter().any(|s| s.sup && s.text == "[1]"));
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
        let fonts: &'static Fonts = Box::leak(Box::default());
        let lay = MdLayout::build(&blocks, fonts, 800.0, 1.0, 6);
        assert_eq!(lay.headings.len(), 1);
        assert_eq!(lay.headings[0].slug, "hello");
        assert_eq!(lay.links.len(), 1);
        assert_eq!(lay.links[0].target, "https://example.com");
        assert_eq!(lay.checks.len(), 1);
        assert_eq!(lay.find("corpeti").len(), 1);
        let y_mid = lay.line_to_y(3.0);
        let l_back = lay.y_to_line(y_mid);
        assert!((l_back - 3.0).abs() < 0.05, "roundtrip line_to_y/y_to_line: {l_back}");
    }

    #[test]
    fn inline_code_with_spaces_merges_into_single_run_per_line() {
        let fonts = Fonts::default();

        // Single inline code span with spaces stays as one TextRun / one pill
        let blocks = parse("- **What each part does:** `./thicket docs`.\n");
        let lay = MdLayout::build(&blocks, &fonts, 800.0, 1.0, 1);
        let code_runs: Vec<&TextRun> = lay
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Run(r) if r.code_bg => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(code_runs.len(), 1, "expected 1 code run, got {:?}", code_runs);
        assert_eq!(code_runs[0].text, "./thicket docs");
        let expected_w = fonts.width_styled(Style::Mono, "./thicket docs", code_runs[0].size);
        assert!((code_runs[0].w - expected_w).abs() < 0.01);

        // Adjacent distinct <kbd> and <code> spans remain separate pills, while spaces inside one stay merged
        let blocks2 = parse("Press <kbd>Ctrl</kbd><kbd>Shift + S</kbd> or <code>a b</code><code>c d</code>.\n");
        let lay2 = MdLayout::build(&blocks2, &fonts, 800.0, 1.0, 1);
        let kbd_texts: Vec<&str> = lay2
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Run(r) if r.kbd_bg => Some(r.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(kbd_texts, vec!["Ctrl", "Shift + S"]);
        let code_texts: Vec<&str> = lay2
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Run(r) if r.code_bg => Some(r.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(code_texts, vec!["a b", "c d"]);

        // Long inline code with spaces wraps cleanly across lines with one run per wrapped line
        let blocks3 = parse("Run `alpha beta gamma delta epsilon zeta eta theta`.\n");
        let lay3 = MdLayout::build(&blocks3, &fonts, 260.0, 1.0, 1);
        let wrapped_runs: Vec<&TextRun> = lay3
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Run(r) if r.code_bg => Some(r),
                _ => None,
            })
            .collect();
        assert!(wrapped_runs.len() >= 2, "expected wrapped code runs, got {:?}", wrapped_runs);
        for r in &wrapped_runs {
            assert!(!r.text.starts_with(' ') && !r.text.ends_with(' '), "wrapped run should not have dangling edge spaces: {:?}", r.text);
        }
        let rejoined = wrapped_runs.iter().map(|r| r.text.as_str()).collect::<Vec<_>>().join(" ");
        assert_eq!(rejoined, "alpha beta gamma delta epsilon zeta eta theta");

        // Standalone single-space inline code is preserved
        let blocks4 = parse("Use ` ` to separate.\n");
        let lay4 = MdLayout::build(&blocks4, &fonts, 800.0, 1.0, 1);
        let space_runs: Vec<&str> = lay4
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Run(r) if r.code_bg => Some(r.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(space_runs, vec![" "]);
    }
}
