//! Pure-Rust syntax highlighting for fenced code blocks + native Mermaid diagram renderer
//! (`flowchart`/`graph` and `sequenceDiagram`).

use crate::paint::{Area, Fonts, Painter, Rgb, ACCENT, BAR, CANVAS, DIM, EDGE, OK, RAISED, TEXT};
use std::collections::HashMap;
use tiny_skia::Pixmap;

// Calm dark-theme syntax palette harmonizing with corpeti-viewer
const SYN_KW: Rgb = [0xc7, 0x92, 0xea]; // soft lavender keywords
const SYN_TYPE: Rgb = [0x82, 0xaa, 0xff]; // sky blue types & macros
const SYN_STR: Rgb = [0xc3, 0xe8, 0x8d]; // sage green strings
const SYN_NUM: Rgb = [0xf7, 0x8c, 0x6c]; // warm coral numbers
const SYN_COM: Rgb = [0x6e, 0x73, 0x82]; // muted slate comments
const SYN_FN: Rgb = [0x89, 0xdd, 0xff]; // ice cyan functions / keys
const SYN_ADD: Rgb = [0x74, 0xc9, 0x8e]; // diff +
const SYN_DEL: Rgb = [0xf0, 0x7a, 0x6a]; // diff -

/// Highlight `code` according to `lang`, returning per-line `(slice, color)` tokens.
pub fn highlight_code(lang: &str, code: &str) -> Vec<Vec<(String, Rgb)>> {
    let l = lang.trim().to_ascii_lowercase();
    if matches!(l.as_str(), "diff" | "patch") {
        return code
            .lines()
            .map(|line| {
                let col = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
                    SYN_TYPE
                } else if line.starts_with('+') {
                    SYN_ADD
                } else if line.starts_with('-') {
                    SYN_DEL
                } else {
                    TEXT
                };
                vec![(line.to_string(), col)]
            })
            .collect();
    }
    let profile = LangProfile::from_name(&l);
    let mut in_block_comment = false;
    let mut out = Vec::new();
    for line in code.lines() {
        out.push(tokenize_line(line, &profile, &mut in_block_comment));
    }
    if out.is_empty() {
        out.push(Vec::new());
    }
    out
}

struct LangProfile {
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    line_comment: &'static str,
    hash_comment: bool,
    c_block_comment: bool,
    kv_lang: bool,
}

impl LangProfile {
    fn from_name(l: &str) -> Self {
        match l {
            "rs" | "rust" => LangProfile {
                keywords: &[
                    "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "for", "in", "while", "loop",
                    "if", "else", "match", "return", "use", "mod", "crate", "self", "Self", "super", "where",
                    "const", "static", "type", "as", "ref", "move", "async", "await", "unsafe", "extern", "break",
                    "continue", "true", "false", "dyn",
                ],
                types: &[
                    "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize",
                    "f32", "f64", "bool", "char", "str", "String", "Vec", "Option", "Result", "Box", "Arc",
                    "Rc", "HashMap", "HashSet", "Some", "None", "Ok", "Err",
                ],
                line_comment: "//",
                hash_comment: false,
                c_block_comment: true,
                kv_lang: false,
            },
            "py" | "python" => LangProfile {
                keywords: &[
                    "def", "class", "if", "elif", "else", "for", "while", "in", "return", "import", "from", "as",
                    "try", "except", "finally", "with", "yield", "lambda", "pass", "break", "continue", "and",
                    "or", "not", "is", "None", "True", "False", "async", "await", "raise", "global", "nonlocal",
                    "assert", "del", "match", "case",
                ],
                types: &["int", "float", "str", "bool", "list", "dict", "set", "tuple", "bytes", "self"],
                line_comment: "",
                hash_comment: true,
                c_block_comment: false,
                kv_lang: false,
            },
            "js" | "ts" | "jsx" | "tsx" | "javascript" | "typescript" => LangProfile {
                keywords: &[
                    "function", "const", "let", "var", "if", "else", "for", "while", "do", "switch", "case",
                    "default", "return", "break", "continue", "import", "export", "from", "class", "extends",
                    "new", "this", "super", "try", "catch", "finally", "throw", "async", "await", "typeof",
                    "instanceof", "in", "of", "true", "false", "null", "undefined", "interface", "type", "enum",
                    "public", "private", "readonly",
                ],
                types: &["number", "string", "boolean", "void", "any", "unknown", "Promise", "Array", "Map", "Set"],
                line_comment: "//",
                hash_comment: false,
                c_block_comment: true,
                kv_lang: false,
            },
            "c" | "cpp" | "c++" | "cc" | "h" | "hpp" | "java" | "kt" | "kotlin" | "cs" | "csharp" | "go" | "golang" => {
                LangProfile {
                    keywords: &[
                        "if", "else", "for", "while", "do", "switch", "case", "default", "return", "break",
                        "continue", "struct", "class", "enum", "union", "typedef", "const", "static", "extern",
                        "inline", "virtual", "override", "public", "private", "protected", "namespace", "using",
                        "template", "typename", "new", "delete", "sizeof", "auto", "true", "false", "nullptr",
                        "NULL", "func", "package", "import", "var", "type", "interface", "defer", "go", "chan",
                        "select", "range", "nil", "val", "fun", "object",
                    ],
                    types: &[
                        "void", "int", "long", "short", "char", "float", "double", "bool", "size_t", "uint8_t",
                        "uint32_t", "uint64_t", "int32_t", "int64_t", "string", "byte", "rune", "error",
                    ],
                    line_comment: "//",
                    hash_comment: false,
                    c_block_comment: true,
                    kv_lang: false,
                }
            }
            "sh" | "bash" | "zsh" | "shell" => LangProfile {
                keywords: &[
                    "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case",
                    "esac", "function", "return", "exit", "export", "local", "set", "unset", "echo", "cd",
                    "sudo", "cargo", "git", "python3", "curl",
                ],
                types: &["true", "false"],
                line_comment: "",
                hash_comment: true,
                c_block_comment: false,
                kv_lang: false,
            },
            "json" | "toml" | "yaml" | "yml" => LangProfile {
                keywords: &["true", "false", "null", "yes", "no"],
                types: &[],
                line_comment: "",
                hash_comment: l != "json",
                c_block_comment: false,
                kv_lang: true,
            },
            "sql" => LangProfile {
                keywords: &[
                    "SELECT", "FROM", "WHERE", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "ON", "GROUP", "BY",
                    "ORDER", "LIMIT", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE", "TABLE",
                    "INDEX", "DROP", "ALTER", "AS", "AND", "OR", "NOT", "IN", "IS", "NULL", "DISTINCT", "HAVING",
                    "select", "from", "where", "join", "on", "group", "by", "order", "limit", "insert", "into",
                    "values", "update", "set", "delete", "create", "table", "as", "and", "or", "not", "null",
                ],
                types: &["INT", "INTEGER", "TEXT", "VARCHAR", "BOOLEAN", "FLOAT", "TIMESTAMP", "BIGINT"],
                line_comment: "--",
                hash_comment: false,
                c_block_comment: true,
                kv_lang: false,
            },
            _ => LangProfile {
                keywords: &["if", "else", "for", "while", "return", "true", "false", "null"],
                types: &[],
                line_comment: "//",
                hash_comment: true,
                c_block_comment: true,
                kv_lang: false,
            },
        }
    }
}

fn tokenize_line(line: &str, prof: &LangProfile, in_block: &mut bool) -> Vec<(String, Rgb)> {
    let mut out: Vec<(String, Rgb)> = Vec::new();
    let push = |out: &mut Vec<(String, Rgb)>, s: &str, c: Rgb| {
        if s.is_empty() {
            return;
        }
        if let Some(last) = out.last_mut() {
            if last.1 == c {
                last.0.push_str(s);
                return;
            }
        }
        out.push((s.to_string(), c));
    };

    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if *in_block {
            if let Some(end) = line[i..].find("*/") {
                push(&mut out, &line[i..i + end + 2], SYN_COM);
                i += end + 2;
                *in_block = false;
                continue;
            } else {
                push(&mut out, &line[i..], SYN_COM);
                break;
            }
        }
        if prof.c_block_comment && line[i..].starts_with("/*") {
            if let Some(end) = line[i + 2..].find("*/") {
                push(&mut out, &line[i..i + 2 + end + 2], SYN_COM);
                i += 2 + end + 2;
            } else {
                push(&mut out, &line[i..], SYN_COM);
                *in_block = true;
                break;
            }
            continue;
        }
        if !prof.line_comment.is_empty() && line[i..].starts_with(prof.line_comment) {
            push(&mut out, &line[i..], SYN_COM);
            break;
        }
        if prof.hash_comment && bytes[i] == b'#' {
            push(&mut out, &line[i..], SYN_COM);
            break;
        }
        // Strings "..." or '...'
        if bytes[i] == b'"' || (bytes[i] == b'\'' && !looks_like_lifetime(line, i)) {
            let q = bytes[i];
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == q {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            let after = line[i..].trim_start();
            let col = if prof.kv_lang && after.starts_with(':') { SYN_FN } else { SYN_STR };
            push(&mut out, &line[start..i], col);
            continue;
        }
        // Numbers
        if bytes[i].is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_') {
                i += 1;
            }
            push(&mut out, &line[start..i], SYN_NUM);
            continue;
        }
        // Identifiers / keywords / types / macros / keys
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let col = if prof.keywords.contains(&word) {
                SYN_KW
            } else if prof.types.contains(&word) || (i < len && bytes[i] == b'!') {
                SYN_TYPE
            } else if prof.kv_lang && line[i..].trim_start().starts_with(['=', ':']) {
                SYN_FN
            } else if i < len && bytes[i] == b'(' {
                SYN_FN
            } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && word.len() > 1 {
                SYN_TYPE
            } else {
                TEXT
            };
            push(&mut out, word, col);
            continue;
        }
        // Single punctuation / UTF-8 char
        let ch = line[i..].chars().next().unwrap();
        let next = i + ch.len_utf8();
        let col = if matches!(ch, '{' | '}' | '[' | ']' | '(' | ')' | ':' | ',' | ';') { DIM } else { TEXT };
        push(&mut out, &line[i..next], col);
        i = next;
    }
    out
}

fn looks_like_lifetime(line: &str, i: usize) -> bool {
    let rest = &line.as_bytes()[i + 1..];
    if rest.is_empty() || !rest[0].is_ascii_alphabetic() {
        return false;
    }
    // Single char literal like `'a'` has closing `'` at offset 2
    if rest.len() >= 2 && rest[1] == b'\'' {
        return false;
    }
    // Rust lifetime like `'a`, `'static` has no closing quote nearby
    !rest.iter().take(12).any(|&b| b == b'\'')
}

// ================================================================ Pure-Rust Mermaid Renderer

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Rect,
    Round,
    Diamond,
    Circle,
}

struct FlowNode {
    label: String,
    shape: Shape,
}

struct FlowEdge {
    from: usize,
    to: usize,
    label: String,
    dashed: bool,
    arrow: bool,
}

/// Render a Mermaid `flowchart`/`graph` or `sequenceDiagram` into a crisp HiDPI `Pixmap`.
/// Returns `(logical_w, logical_h, pixmap)` or `None` if unsupported.
pub fn render_mermaid(code: &str, fonts: &Fonts, max_w: f32) -> Option<(f32, f32, Pixmap)> {
    let first = code
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("%%"))?;
    let low = first.to_ascii_lowercase();
    if low.starts_with("sequencediagram") {
        render_sequence(code, fonts, max_w)
    } else if low.starts_with("flowchart") || low.starts_with("graph") {
        let horizontal = low.contains(" lr") || low.contains(" rl");
        render_flowchart(code, fonts, max_w, horizontal)
    } else {
        None
    }
}

fn render_flowchart(code: &str, fonts: &Fonts, max_w: f32, horizontal: bool) -> Option<(f32, f32, Pixmap)> {
    let mut nodes: Vec<FlowNode> = Vec::new();
    let mut idx_map: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<FlowEdge> = Vec::new();

    let mut ensure_node = |raw: &str| -> Option<usize> {
        let (id, label, shape) = parse_flow_node_token(raw)?;
        if let Some(&idx) = idx_map.get(&id) {
            if label != id {
                nodes[idx].label = label;
                nodes[idx].shape = shape;
            }
            Some(idx)
        } else {
            let idx = nodes.len();
            idx_map.insert(id, idx);
            nodes.push(FlowNode { label, shape });
            Some(idx)
        }
    };

    for raw_line in code.lines().skip(1) {
        let line = raw_line.trim().trim_end_matches(';');
        if line.is_empty()
            || line.starts_with("%%")
            || line.starts_with("subgraph")
            || line == "end"
            || line.starts_with("style ")
            || line.starts_with("classDef ")
            || line.starts_with("class ")
        {
            continue;
        }
        if let Some((lhs, op, lbl, rhs)) = split_flow_edge(line) {
            if let (Some(a), Some(b)) = (ensure_node(lhs), ensure_node(rhs)) {
                edges.push(FlowEdge {
                    from: a,
                    to: b,
                    label: lbl,
                    dashed: op.contains('.'),
                    arrow: op.contains('>'),
                });
            }
        } else {
            let _ = ensure_node(line);
        }
    }
    if nodes.is_empty() {
        return None;
    }

    // Layered topological assignment (simple Sugiyama-style ranks)
    let n = nodes.len();
    let mut rank = vec![0usize; n];
    for _ in 0..n {
        let mut changed = false;
        for e in &edges {
            if e.from != e.to && rank[e.to] <= rank[e.from] && rank[e.from] < n {
                rank[e.to] = rank[e.from] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let max_rank = rank.iter().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_rank + 1];
    for (i, &r) in rank.iter().enumerate() {
        layers[r].push(i);
    }

    // Measure each node box
    let fs = 12.2f32;
    let sizes: Vec<(f32, f32)> = nodes
        .iter()
        .map(|nd| {
            let tw = fonts.width(&nd.label, fs);
            match nd.shape {
                Shape::Diamond => ((tw + 38.0).clamp(84.0, 210.0), 46.0),
                Shape::Circle => {
                    let d = (tw + 22.0).clamp(44.0, 120.0);
                    (d, d)
                }
                _ => ((tw + 28.0).clamp(76.0, 220.0), 36.0),
            }
        })
        .collect();

    let pad = 22.0f32;
    let gap_main = 56.0f32;
    let gap_cross = 26.0f32;
    let mut centers = vec![(0.0f32, 0.0f32); n];
    let (total_w, total_h);

    if horizontal {
        let layer_w: Vec<f32> = layers
            .iter()
            .map(|l| l.iter().map(|&i| sizes[i].0).fold(0.0f32, f32::max))
            .collect();
        let max_col_h = layers
            .iter()
            .map(|l| l.iter().map(|&i| sizes[i].1).sum::<f32>() + gap_cross * l.len().saturating_sub(1) as f32)
            .fold(0.0f32, f32::max);
        let mut x = pad;
        for (li, l) in layers.iter().enumerate() {
            let col_h = l.iter().map(|&i| sizes[i].1).sum::<f32>() + gap_cross * l.len().saturating_sub(1) as f32;
            let mut y = pad + (max_col_h - col_h) * 0.5;
            for &i in l {
                centers[i] = (x + layer_w[li] * 0.5, y + sizes[i].1 * 0.5);
                y += sizes[i].1 + gap_cross;
            }
            x += layer_w[li] + gap_main;
        }
        total_w = (x - gap_main + pad).max(160.0);
        total_h = (max_col_h + pad * 2.0).max(96.0);
    } else {
        let layer_h: Vec<f32> = layers
            .iter()
            .map(|l| l.iter().map(|&i| sizes[i].1).fold(0.0f32, f32::max))
            .collect();
        let max_row_w = layers
            .iter()
            .map(|l| l.iter().map(|&i| sizes[i].0).sum::<f32>() + gap_cross * l.len().saturating_sub(1) as f32)
            .fold(0.0f32, f32::max);
        let mut y = pad;
        for (li, l) in layers.iter().enumerate() {
            let row_w = l.iter().map(|&i| sizes[i].0).sum::<f32>() + gap_cross * l.len().saturating_sub(1) as f32;
            let mut x = pad + (max_row_w - row_w) * 0.5;
            for &i in l {
                centers[i] = (x + sizes[i].0 * 0.5, y + layer_h[li] * 0.5);
                x += sizes[i].0 + gap_cross;
            }
            y += layer_h[li] + gap_main;
        }
        total_w = (max_row_w + pad * 2.0).max(180.0);
        total_h = (y - gap_main + pad).max(96.0);
    }

    let fit = if total_w > max_w && max_w > 120.0 { max_w / total_w } else { 1.0 };
    let k = 2.0 * fit;
    let mut p = Painter::new(Area::new(0.0, 0.0, total_w, total_h), k, fonts);
    p.rect(Area::new(0.0, 0.0, total_w, total_h), 8.0, [0x20, 0x22, 0x27], 1.0);
    p.stroke_rect(Area::new(0.5, 0.5, total_w - 1.0, total_h - 1.0), 8.0, 1.0, RAISED, 0.9);

    // Draw edges first
    for e in &edges {
        let (ax, ay) = centers[e.from];
        let (bx, by) = centers[e.to];
        let (aw, ah) = sizes[e.from];
        let (bw, bh) = sizes[e.to];
        let (sx, sy, ex, ey) = if horizontal {
            let dir = if bx >= ax { 1.0 } else { -1.0 };
            (ax + dir * aw * 0.5, ay, bx - dir * bw * 0.5, by)
        } else {
            let dir = if by >= ay { 1.0 } else { -1.0 };
            (ax, ay + dir * ah * 0.5, bx, by - dir * bh * 0.5)
        };
        let col = if e.dashed { DIM } else { [0xb2, 0xb6, 0xc2] };
        p.polyline(&[(sx, sy), (ex, ey)], 1.5, col, 0.95);
        if e.arrow {
            let ang = (ey - sy).atan2(ex - sx);
            let a1 = ang + 2.65;
            let a2 = ang - 2.65;
            let al = 7.5;
            p.polyline(&[(ex + a1.cos() * al, ey + a1.sin() * al), (ex, ey), (ex + a2.cos() * al, ey + a2.sin() * al)], 1.5, col, 1.0);
        }
        if !e.label.is_empty() {
            let mx = (sx + ex) * 0.5;
            let my = (sy + ey) * 0.5;
            let lw = fonts.width(&e.label, 10.5) + 10.0;
            let box_a = Area::new(mx - lw * 0.5, my - 9.0, lw, 18.0);
            p.rect(box_a, 4.0, CANVAS, 0.95);
            p.label(&e.label, box_a, 10.5, ACCENT);
        }
    }

    // Draw nodes
    for (i, nd) in nodes.iter().enumerate() {
        let (cx, cy) = centers[i];
        let (nw, nh) = sizes[i];
        let box_a = Area::new(cx - nw * 0.5, cy - nh * 0.5, nw, nh);
        match nd.shape {
            Shape::Diamond => {
                let pts = [(cx, cy - nh * 0.5), (cx + nw * 0.5, cy), (cx, cy + nh * 0.5), (cx - nw * 0.5, cy), (cx, cy - nh * 0.5)];
                p.polyline(&pts, 1.5, ACCENT, 0.95);
                p.label(&nd.label, box_a, fs, TEXT);
            }
            Shape::Circle => {
                p.rect(box_a, nw * 0.5, BAR, 1.0);
                p.stroke_rect(box_a, nw * 0.5, 1.4, OK, 0.9);
                p.label(&nd.label, box_a, fs, TEXT);
            }
            Shape::Round => {
                p.rect(box_a, nh * 0.45, BAR, 1.0);
                p.stroke_rect(box_a, nh * 0.45, 1.4, [0x7e, 0xa8, 0xf8], 0.9);
                p.label(&nd.label, box_a, fs, TEXT);
            }
            Shape::Rect => {
                p.rect(box_a, 6.0, BAR, 1.0);
                p.stroke_rect(box_a, 6.0, 1.4, [0x6e, 0x76, 0x86], 0.95);
                p.label(&nd.label, box_a, fs, TEXT);
            }
        }
    }

    Some((total_w * fit, total_h * fit, p.pix))
}

fn render_sequence(code: &str, fonts: &Fonts, max_w: f32) -> Option<(f32, f32, Pixmap)> {
    let mut actors: Vec<String> = Vec::new();
    let mut msgs: Vec<(usize, usize, String, bool)> = Vec::new();
    let mut ensure_actor = |name: &str| -> usize {
        let n = name.trim().to_string();
        if let Some(i) = actors.iter().position(|a| a == &n) {
            i
        } else {
            actors.push(n);
            actors.len() - 1
        }
    };
    for raw in code.lines().skip(1) {
        let l = raw.trim();
        if l.is_empty() || l.starts_with("%%") {
            continue;
        }
        if let Some(rest) = l.strip_prefix("participant ").or_else(|| l.strip_prefix("actor ")) {
            let name = rest.split(" as ").next().unwrap_or(rest).trim();
            ensure_actor(name);
            continue;
        }
        for op in ["-->>", "->>", "-->", "->"] {
            if let Some((a, rest)) = l.split_once(op) {
                let (b, label) = rest.split_once(':').unwrap_or((rest, ""));
                let ia = ensure_actor(a);
                let ib = ensure_actor(b);
                msgs.push((ia, ib, label.trim().to_string(), op.starts_with("--")));
                break;
            }
        }
    }
    if actors.is_empty() {
        return None;
    }
    let col_w = 148.0f32;
    let pad = 22.0f32;
    let total_w = (actors.len() as f32 * col_w + pad * 2.0).max(240.0);
    let top_h = 34.0f32;
    let row_h = 38.0f32;
    let total_h = pad * 2.0 + top_h + 18.0 + (msgs.len().max(1) as f32) * row_h + 16.0;
    let fit = if total_w > max_w && max_w > 120.0 { max_w / total_w } else { 1.0 };
    let mut p = Painter::new(Area::new(0.0, 0.0, total_w, total_h), 2.0 * fit, fonts);
    p.rect(Area::new(0.0, 0.0, total_w, total_h), 8.0, [0x20, 0x22, 0x27], 1.0);
    p.stroke_rect(Area::new(0.5, 0.5, total_w - 1.0, total_h - 1.0), 8.0, 1.0, RAISED, 0.9);

    let xs: Vec<f32> = (0..actors.len()).map(|i| pad + (i as f32 + 0.5) * col_w).collect();
    for (i, name) in actors.iter().enumerate() {
        let bw = (fonts.width(name, 12.2) + 24.0).clamp(76.0, col_w - 14.0);
        let box_a = Area::new(xs[i] - bw * 0.5, pad, bw, top_h);
        p.rect(box_a, 6.0, BAR, 1.0);
        p.stroke_rect(box_a, 6.0, 1.3, [0x7e, 0xa8, 0xf8], 0.9);
        p.label(name, box_a, 12.2, TEXT);
        p.polyline(&[(xs[i], pad + top_h), (xs[i], total_h - pad)], 1.1, EDGE, 0.95);
    }
    for (mi, (a, b, label, dashed)) in msgs.iter().enumerate() {
        let y = pad + top_h + 26.0 + mi as f32 * row_h;
        let (x0, x1) = (xs[*a], xs[*b]);
        let col = if *dashed { DIM } else { ACCENT };
        if a == b {
            p.polyline(&[(x0, y - 6.0), (x0 + 36.0, y - 6.0), (x0 + 36.0, y + 8.0), (x0, y + 8.0)], 1.4, col, 1.0);
        } else {
            p.polyline(&[(x0, y), (x1, y)], 1.5, col, 1.0);
            let dir = if x1 > x0 { -1.0 } else { 1.0 };
            p.polyline(&[(x1 + dir * 7.0, y - 4.0), (x1, y), (x1 + dir * 7.0, y + 4.0)], 1.5, col, 1.0);
        }
        if !label.is_empty() {
            let lw = fonts.width(label, 11.2);
            let lx = if a == b { x0 + 42.0 } else { (x0 + x1 - lw) * 0.5 };
            p.text(label, lx, y - 6.0, 11.2, TEXT);
        }
    }
    Some((total_w * fit, total_h * fit, p.pix))
}

fn split_flow_edge(line: &str) -> Option<(&str, &str, String, &str)> {
    for op in ["-.->", "==>", "-->", "---"] {
        if let Some(pos) = line.find(op) {
            let lhs = line[..pos].trim();
            let mut rhs = line[pos + op.len()..].trim();
            let mut lbl = String::new();
            if let Some(rest) = rhs.strip_prefix('|') {
                if let Some(end) = rest.find('|') {
                    lbl = rest[..end].trim().to_string();
                    rhs = rest[end + 1..].trim();
                }
            }
            if !lhs.is_empty() && !rhs.is_empty() {
                return Some((lhs, op, lbl, rhs));
            }
        }
    }
    None
}

fn parse_flow_node_token(raw: &str) -> Option<(String, String, Shape)> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    for (open, close, shape) in [
        ("((", "))", Shape::Circle),
        ("([", "])", Shape::Round),
        ("[", "]", Shape::Rect),
        ("(", ")", Shape::Round),
        ("{", "}", Shape::Diamond),
    ] {
        if let Some(i) = t.find(open) {
            if let Some(rest) = t[i + open.len()..].strip_suffix(close) {
                let id = t[..i].trim();
                if !id.is_empty() {
                    let lbl = rest.trim().trim_matches('"').to_string();
                    return Some((id.to_string(), if lbl.is_empty() { id.to_string() } else { lbl }, shape));
                }
            }
        }
    }
    let id = t.split_whitespace().next()?;
    Some((id.to_string(), id.to_string(), Shape::Rect))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_and_renders_mermaid() {
        let toks = highlight_code("rust", "fn main() {\n    let x = 42; // hi\n}");
        assert_eq!(toks.len(), 3);
        assert!(toks[0].iter().any(|(s, c)| s == "fn" && *c == SYN_KW));
        assert!(toks[1].iter().any(|(s, c)| s == "42" && *c == SYN_NUM));
        assert!(toks[1].iter().any(|(s, c)| s.contains("// hi") && *c == SYN_COM));

        let fonts: &'static Fonts = Box::leak(Box::default());
        let (w, h, pix) = render_mermaid("flowchart LR\nA[Start] -->|go| B{Check}\nB --> C((Done))", fonts, 640.0).unwrap();
        assert!(w > 100.0 && h > 50.0 && pix.width() > 0);
        let (sw, sh, spix) = render_mermaid("sequenceDiagram\nAlice->>Bob: Hello\nBob-->>Alice: Hi!", fonts, 640.0).unwrap();
        assert!(sw > 100.0 && sh > 50.0 && spix.width() > 0);
    }
}
