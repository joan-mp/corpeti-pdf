//! Fast, zero-dependency pure-Rust LaTeX math parser and TeX box-model renderer.
//!
//! Renders inline (`$...$`) and display (`$$...$$`, ```` ```math ````) equations
//! directly onto `tiny-skia` via our cached system font outlines (`STIX Two Math` /
//! `Noto Sans Math` / serif fallbacks) plus crisp vector paths for fractions,
//! radicals, accents, and dynamically scaled delimiters.

use crate::paint::{Area, Fonts, Painter, Rgb, Style};

// ---------------------------------------------------------------------------
// AST
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum AtomKind {
    Ord,
    Func,  // upright named function (\sin, \cos, \log) -> thin space before Ord
    Op,    // big operator (\sum, \int, \lim)
    Bin,   // +, -, \times, \cdot
    Rel,   // =, <, >, \le, \to, \in
    Punct, // , ; :
    Open,  // ( [ {
    Close, // ) ] }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontVariant {
    Normal,
    Upright,
    Bold,
    Italic,
    Blackboard,
    Calligraphic,
    Fraktur,
    Mono,
}

#[derive(Clone, Debug)]
enum Node {
    Seq(Vec<Node>),
    Symbol { text: String, style: Style, kind: AtomKind, scale: f32 },
    Text(String),
    Space(f32), // in em
    Script { base: Box<Node>, sub: Option<Box<Node>>, sup: Option<Box<Node>>, limits: bool },
    Frac { num: Box<Node>, den: Box<Node>, bar: bool, display_override: Option<bool> },
    Sqrt { index: Option<Box<Node>>, body: Box<Node> },
    Delim { left: String, right: String, body: Box<Node> },
    Accent { kind: AccentKind, body: Box<Node> },
    OverUnder { over: Option<Box<Node>>, under: Option<Box<Node>>, body: Box<Node> },
    Matrix { rows: Vec<Vec<Node>>, left: String, right: String, align_mode: MatrixAlign },
    Styled { variant: FontVariant, body: Box<Node> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccentKind {
    Hat,
    Bar,
    Overline,
    Underline,
    Vec,
    Tilde,
    Dot,
    Ddot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatrixAlign {
    Center,
    Left,
    Aligned, // alternating right / left pairs (align / aligned)
}

// ---------------------------------------------------------------------------
// Lexer & Recursive-Descent Parser
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Cmd(String),
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Caret,
    Underscore,
    Amp,
    Newline, // \\
    Space,
    Char(char),
}

fn tokenize(src: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '%' => {
                // TeX comment to end of line
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ' ' | '\t' | '\r' | '\n' => {
                if !matches!(out.last(), Some(Tok::Space)) {
                    out.push(Tok::Space);
                }
                i += 1;
            }
            '{' => {
                out.push(Tok::LBrace);
                i += 1;
            }
            '}' => {
                out.push(Tok::RBrace);
                i += 1;
            }
            '[' => {
                out.push(Tok::LBracket);
                i += 1;
            }
            ']' => {
                out.push(Tok::RBracket);
                i += 1;
            }
            '^' => {
                out.push(Tok::Caret);
                i += 1;
            }
            '_' => {
                out.push(Tok::Underscore);
                i += 1;
            }
            '&' => {
                out.push(Tok::Amp);
                i += 1;
            }
            '\\' => {
                i += 1;
                if i >= chars.len() {
                    break;
                }
                if chars[i] == '\\' {
                    out.push(Tok::Newline);
                    i += 1;
                } else if chars[i].is_ascii_alphabetic() {
                    let start = i;
                    while i < chars.len() && chars[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    // Allow optional trailing '*' for environments/commands like align*
                    let name: String = chars[start..i].iter().collect();
                    out.push(Tok::Cmd(name));
                } else {
                    let sym = chars[i];
                    i += 1;
                    out.push(Tok::Cmd(sym.to_string()));
                }
            }
            _ => {
                out.push(Tok::Char(c));
                i += 1;
            }
        }
    }
    out
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    depth: u32,
}

impl Parser {
    fn new(src: &str) -> Self {
        Parser { toks: tokenize(src), pos: 0, depth: 0 }
    }

    fn skip_spaces(&mut self) {
        while matches!(self.toks.get(self.pos), Some(Tok::Space)) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<&Tok> {
        let mut p = self.pos;
        while matches!(self.toks.get(p), Some(Tok::Space)) {
            p += 1;
        }
        self.toks.get(p)
    }

    fn next(&mut self) -> Option<Tok> {
        self.skip_spaces();
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn next_raw(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn parse_seq(&mut self, stop_at: Stop) -> Node {
        if self.depth > 48 {
            return Node::Seq(Vec::new());
        }
        self.depth += 1;
        let mut items = Vec::new();
        while let Some(tok) = self.peek() {
            match (tok, stop_at) {
                (Tok::RBrace, Stop::RBrace) => {
                    self.next();
                    break;
                }
                (Tok::RBracket, Stop::RBracket) => {
                    self.next();
                    break;
                }
                (Tok::Amp | Tok::Newline, Stop::Cell) => break,
                (Tok::Cmd(c), Stop::Cell) if c == "end" => break,
                (Tok::Cmd(c), Stop::Right) if c == "right" => break,
                (Tok::RBrace, _) => {
                    self.next();
                    continue;
                }
                _ => {}
            }
            if let Some(n) = self.parse_scripted() {
                items.push(n);
            }
        }
        self.depth -= 1;
        if items.len() == 1 {
            items.pop().unwrap()
        } else {
            Node::Seq(items)
        }
    }

    fn parse_scripted(&mut self) -> Option<Node> {
        let mut base = self.parse_atom()?;
        let mut sub: Option<Node> = None;
        let mut sup: Option<Node> = None;
        let mut limits_override: Option<bool> = None;

        loop {
            match self.peek() {
                Some(Tok::Cmd(c)) if c == "limits" => {
                    self.next();
                    limits_override = Some(true);
                }
                Some(Tok::Cmd(c)) if c == "nolimits" => {
                    self.next();
                    limits_override = Some(false);
                }
                Some(Tok::Char('\'')) => {
                    self.next();
                    let prime = Node::Symbol { text: "′".into(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 };
                    sup = Some(match sup {
                        None => prime,
                        Some(Node::Seq(mut v)) => {
                            v.push(prime);
                            Node::Seq(v)
                        }
                        Some(prev) => Node::Seq(vec![prev, prime]),
                    });
                }
                Some(Tok::Underscore) => {
                    self.next();
                    let arg = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                    sub = Some(arg);
                }
                Some(Tok::Caret) => {
                    self.next();
                    let arg = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                    sup = Some(arg);
                }
                _ => break,
            }
        }

        if sub.is_some() || sup.is_some() {
            let default_limits = matches!(&base, Node::Symbol { kind: AtomKind::Op, text, .. } if !text.starts_with('∫') && !text.starts_with('∬') && !text.starts_with('∭') && !text.starts_with('∮'));
            let limits = limits_override.unwrap_or(default_limits);
            base = Node::Script { base: Box::new(base), sub: sub.map(Box::new), sup: sup.map(Box::new), limits };
        }
        Some(base)
    }

    fn parse_arg(&mut self) -> Option<Node> {
        match self.peek()? {
            Tok::LBrace => {
                self.next();
                Some(self.parse_seq(Stop::RBrace))
            }
            _ => self.parse_atom(),
        }
    }

    fn parse_raw_braced(&mut self) -> String {
        if self.peek() != Some(&Tok::LBrace) {
            return match self.next() {
                Some(Tok::Char(c)) => c.to_string(),
                Some(Tok::Cmd(c)) => c,
                _ => String::new(),
            };
        }
        self.next();
        let mut out = String::new();
        let mut depth = 1usize;
        while let Some(t) = self.next_raw() {
            match t {
                Tok::LBrace => depth += 1,
                Tok::RBrace => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                Tok::Space => out.push(' '),
                Tok::Char(c) => out.push(c),
                Tok::Cmd(c) => {
                    if c == " " {
                        out.push(' ');
                    } else if let Some((sym, _)) = lookup_symbol(&c) {
                        out.push_str(sym);
                    } else {
                        out.push_str(&c);
                    }
                }
                Tok::LBracket => out.push('['),
                Tok::RBracket => out.push(']'),
                Tok::Amp => out.push('&'),
                Tok::Underscore => out.push('_'),
                Tok::Caret => out.push('^'),
                Tok::Newline => out.push(' '),
            }
        }
        out
    }

    fn parse_delim_token(&mut self) -> String {
        match self.next() {
            Some(Tok::Char('.')) => String::new(),
            Some(Tok::Char(c)) => c.to_string(),
            Some(Tok::LBracket) => "[".into(),
            Some(Tok::RBracket) => "]".into(),
            Some(Tok::Cmd(c)) => match c.as_str() {
                "{" | "lbrace" => "{".into(),
                "}" | "rbrace" => "}".into(),
                "|" | "Vert" | "lVert" | "rVert" => "‖".into(),
                "vert" | "lvert" | "rvert" => "|".into(),
                "langle" => "⟨".into(),
                "rangle" => "⟩".into(),
                "lfloor" => "⌊".into(),
                "rfloor" => "⌋".into(),
                "lceil" => "⌈".into(),
                "rceil" => "⌉".into(),
                "backslash" => "\\".into(),
                other => other.into(),
            },
            _ => String::new(),
        }
    }

    fn parse_atom(&mut self) -> Option<Node> {
        let tok = self.next()?;
        match tok {
            Tok::LBrace => Some(self.parse_seq(Stop::RBrace)),
            Tok::RBrace => None,
            Tok::LBracket => Some(Node::Symbol { text: "[".into(), style: Style::Math, kind: AtomKind::Open, scale: 1.0 }),
            Tok::RBracket => Some(Node::Symbol { text: "]".into(), style: Style::Math, kind: AtomKind::Close, scale: 1.0 }),
            Tok::Amp | Tok::Newline | Tok::Space => None,
            Tok::Caret | Tok::Underscore => Some(Node::Space(0.0)),
            Tok::Char(c) => Some(char_node(c)),
            Tok::Cmd(cmd) => Some(self.parse_cmd(&cmd)),
        }
    }

    fn parse_cmd(&mut self, cmd: &str) -> Node {
        match cmd {
            // Fractions & binomials
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let num = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let den = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let disp = match cmd {
                    "dfrac" | "cfrac" => Some(true),
                    "tfrac" => Some(false),
                    _ => None,
                };
                Node::Frac { num: Box::new(num), den: Box::new(den), bar: true, display_override: disp }
            }
            "binom" | "dbinom" | "tbinom" => {
                let num = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let den = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let frac = Node::Frac { num: Box::new(num), den: Box::new(den), bar: false, display_override: None };
                Node::Delim { left: "(".into(), right: ")".into(), body: Box::new(frac) }
            }
            // Radicals
            "sqrt" => {
                let index = if self.peek() == Some(&Tok::LBracket) {
                    self.next();
                    Some(Box::new(self.parse_seq(Stop::RBracket)))
                } else {
                    None
                };
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Sqrt { index, body: Box::new(body) }
            }
            // Scaling delimiters
            "left" => {
                let left = self.parse_delim_token();
                let body = self.parse_seq(Stop::Right);
                let right = if matches!(self.peek(), Some(Tok::Cmd(c)) if c == "right") {
                    self.next();
                    self.parse_delim_token()
                } else {
                    String::new()
                };
                Node::Delim { left, right, body: Box::new(body) }
            }
            "right" => {
                let _ = self.parse_delim_token();
                Node::Space(0.0)
            }
            "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "Bigl" | "Bigr" | "biggl" | "biggr" | "Biggl" | "Biggr" => {
                let scale = match cmd {
                    "big" | "bigl" | "bigr" => 1.2,
                    "Big" | "Bigl" | "Bigr" => 1.45,
                    "bigg" | "biggl" | "biggr" => 1.75,
                    _ => 2.05,
                };
                let d = self.parse_delim_token();
                Node::Symbol { text: d, style: Style::Math, kind: AtomKind::Ord, scale }
            }
            // Environments (matrices, cases, aligned)
            "begin" => {
                let env = self.parse_raw_braced();
                // Skip optional column spec for \begin{array}{cc}
                if env == "array" && self.peek() == Some(&Tok::LBrace) {
                    let _ = self.parse_raw_braced();
                }
                let mut rows: Vec<Vec<Node>> = Vec::new();
                let mut cur_row: Vec<Node> = Vec::new();
                while self.peek().is_some() {
                    if matches!(self.peek(), Some(Tok::Cmd(c)) if c == "end") {
                        self.next();
                        let _ = self.parse_raw_braced();
                        break;
                    }
                    let cell = self.parse_seq(Stop::Cell);
                    cur_row.push(cell);
                    match self.peek() {
                        Some(Tok::Amp) => {
                            self.next();
                        }
                        Some(Tok::Newline) => {
                            self.next();
                            // Skip optional spacing argument \\[4pt]
                            if self.peek() == Some(&Tok::LBracket) {
                                self.next();
                                let _ = self.parse_seq(Stop::RBracket);
                            }
                            rows.push(std::mem::take(&mut cur_row));
                        }
                        Some(Tok::Cmd(c)) if c == "end" => {
                            self.next();
                            let _ = self.parse_raw_braced();
                            break;
                        }
                        _ => break,
                    }
                }
                if !cur_row.is_empty() && !(cur_row.len() == 1 && matches!(&cur_row[0], Node::Seq(v) if v.is_empty())) {
                    rows.push(cur_row);
                }
                let (left, right, align_mode) = match env.trim_end_matches('*') {
                    "pmatrix" => ("(".into(), ")".into(), MatrixAlign::Center),
                    "bmatrix" => ("[".into(), "]".into(), MatrixAlign::Center),
                    "Bmatrix" => ("{".into(), "}".into(), MatrixAlign::Center),
                    "vmatrix" => ("|".into(), "|".into(), MatrixAlign::Center),
                    "Vmatrix" => ("‖".into(), "‖".into(), MatrixAlign::Center),
                    "cases" | "dcases" => ("{".into(), String::new(), MatrixAlign::Left),
                    "aligned" | "align" | "eqnarray" | "split" => (String::new(), String::new(), MatrixAlign::Aligned),
                    "gathered" | "gather" => (String::new(), String::new(), MatrixAlign::Center),
                    _ => (String::new(), String::new(), MatrixAlign::Center),
                };
                Node::Matrix { rows, left, right, align_mode }
            }
            "end" => {
                let _ = self.parse_raw_braced();
                Node::Space(0.0)
            }
            // Accents & decorations
            "hat" | "widehat" => Node::Accent { kind: AccentKind::Hat, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "bar" => Node::Accent { kind: AccentKind::Bar, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "overline" => Node::Accent { kind: AccentKind::Overline, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "underline" => Node::Accent { kind: AccentKind::Underline, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "vec" | "overrightarrow" => Node::Accent { kind: AccentKind::Vec, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "tilde" | "widetilde" => Node::Accent { kind: AccentKind::Tilde, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "dot" => Node::Accent { kind: AccentKind::Dot, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "ddot" => Node::Accent { kind: AccentKind::Ddot, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "overset" => {
                let over = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::OverUnder { over: Some(Box::new(over)), under: None, body: Box::new(body) }
            }
            "underset" => {
                let under = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::OverUnder { over: None, under: Some(Box::new(under)), body: Box::new(body) }
            }
            // Text & font styles
            "text" | "textrm" | "mbox" | "operatorname" => Node::Text(self.parse_raw_braced()),
            "mathrm" | "rm" => Node::Styled { variant: FontVariant::Upright, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathbf" | "textbf" | "boldsymbol" | "bm" => Node::Styled { variant: FontVariant::Bold, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathit" | "textit" => Node::Styled { variant: FontVariant::Italic, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathbb" => Node::Styled { variant: FontVariant::Blackboard, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathcal" | "mathscr" => Node::Styled { variant: FontVariant::Calligraphic, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathfrak" => Node::Styled { variant: FontVariant::Fraktur, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathtt" | "texttt" => Node::Styled { variant: FontVariant::Mono, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathsf" => Node::Styled { variant: FontVariant::Upright, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            // Ignore formatting directives cleanly
            "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle" | "nonumber" | "notag" | "notag*" => Node::Space(0.0),
            "color" | "textcolor" => {
                let _ = self.parse_raw_braced();
                if cmd == "textcolor" {
                    self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))
                } else {
                    Node::Space(0.0)
                }
            }
            "pmod" => {
                let arg = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Seq(vec![
                    Node::Space(0.45),
                    Node::Symbol { text: "(".into(), style: Style::Math, kind: AtomKind::Open, scale: 1.0 },
                    Node::Symbol { text: "mod".into(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 },
                    Node::Space(0.28),
                    arg,
                    Node::Symbol { text: ")".into(), style: Style::Math, kind: AtomKind::Close, scale: 1.0 },
                ])
            }
            // Explicit spacing
            "," => Node::Space(0.17),
            ":" | ">" => Node::Space(0.22),
            ";" => Node::Space(0.28),
            " " => Node::Space(0.32),
            "!" => Node::Space(-0.14),
            "quad" => Node::Space(1.0),
            "qquad" => Node::Space(2.0),
            // Named operators with above/below limits in display mode
            "lim" | "limsup" | "liminf" | "sup" | "inf" | "max" | "min" | "det" | "arg" | "Pr" | "argmax" | "argmin" => {
                let txt = match cmd {
                    "limsup" => "lim sup",
                    "liminf" => "lim inf",
                    "argmax" => "arg max",
                    "argmin" => "arg min",
                    _ => cmd,
                };
                Node::Symbol { text: txt.into(), style: Style::Math, kind: AtomKind::Op, scale: 1.0 }
            }
            // Standard upright math functions
            "sin" | "cos" | "tan" | "cot" | "sec" | "csc" | "arcsin" | "arccos" | "arctan"
            | "sinh" | "cosh" | "tanh" | "coth" | "log" | "ln" | "lg" | "exp" | "gcd" | "lcm"
            | "dim" | "ker" | "deg" | "hom" | "mod" | "bmod" | "Tr" | "tr" | "rank" | "span" | "Var" | "Cov" => {
                let txt = if cmd == "bmod" { "mod" } else { cmd };
                Node::Symbol { text: txt.into(), style: Style::Math, kind: AtomKind::Func, scale: 1.0 }
            }
            // Big operators
            "sum" => Node::Symbol { text: "∑".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.48 },
            "prod" => Node::Symbol { text: "∏".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.48 },
            "coprod" => Node::Symbol { text: "∐".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.48 },
            "int" => Node::Symbol { text: "∫".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "iint" => Node::Symbol { text: "∬".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "iiint" => Node::Symbol { text: "∭".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "oint" => Node::Symbol { text: "∮".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "bigcup" => Node::Symbol { text: "⋃".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigcap" => Node::Symbol { text: "⋂".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigoplus" => Node::Symbol { text: "⨁".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigotimes" => Node::Symbol { text: "⨂".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigvee" => Node::Symbol { text: "⋁".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigwedge" => Node::Symbol { text: "⋀".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            // Escaped punctuation & symbols
            _ => {
                if let Some((sym, kind)) = lookup_symbol(cmd) {
                    let is_lower_greek = matches!(
                        cmd,
                        "alpha" | "beta" | "gamma" | "delta" | "epsilon" | "varepsilon" | "zeta" | "eta" | "theta"
                        | "vartheta" | "iota" | "kappa" | "lambda" | "mu" | "nu" | "xi" | "pi" | "varpi"
                        | "rho" | "varrho" | "sigma" | "varsigma" | "tau" | "upsilon" | "phi" | "varphi"
                        | "chi" | "psi" | "omega"
                    );
                    Node::Symbol {
                        text: sym.into(),
                        style: if is_lower_greek { Style::MathItalic } else { Style::Math },
                        kind,
                        scale: 1.0,
                    }
                } else {
                    // Graceful fallback for unknown commands
                    Node::Symbol { text: format!("\\{cmd}"), style: Style::Mono, kind: AtomKind::Ord, scale: 0.88 }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Eof,
    RBrace,
    RBracket,
    Right,
    Cell,
}

fn char_node(c: char) -> Node {
    match c {
        'a'..='z' | 'A'..='Z' => Node::Symbol { text: c.to_string(), style: Style::MathItalic, kind: AtomKind::Ord, scale: 1.0 },
        '0'..='9' | '.' => Node::Symbol { text: c.to_string(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 },
        '+' => Node::Symbol { text: "+".into(), style: Style::Math, kind: AtomKind::Bin, scale: 1.0 },
        '-' => Node::Symbol { text: "−".into(), style: Style::Math, kind: AtomKind::Bin, scale: 1.0 },
        '*' => Node::Symbol { text: "∗".into(), style: Style::Math, kind: AtomKind::Bin, scale: 1.0 },
        '=' | '<' | '>' => Node::Symbol { text: c.to_string(), style: Style::Math, kind: AtomKind::Rel, scale: 1.0 },
        ',' | ';' => Node::Symbol { text: c.to_string(), style: Style::Math, kind: AtomKind::Punct, scale: 1.0 },
        ':' => Node::Symbol { text: ":".into(), style: Style::Math, kind: AtomKind::Rel, scale: 1.0 },
        '(' => Node::Symbol { text: "(".into(), style: Style::Math, kind: AtomKind::Open, scale: 1.0 },
        ')' => Node::Symbol { text: ")".into(), style: Style::Math, kind: AtomKind::Close, scale: 1.0 },
        '~' => Node::Space(0.28),
        _ => Node::Symbol { text: c.to_string(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 },
    }
}

fn lookup_symbol(cmd: &str) -> Option<(&'static str, AtomKind)> {
    use AtomKind::*;
    Some(match cmd {
        // Escaped literal characters
        "{" | "lbrace" => ("{", Open),
        "}" | "rbrace" => ("}", Close),
        "%" => ("%", Ord),
        "$" => ("$", Ord),
        "&" => ("&", Ord),
        "#" => ("#", Ord),
        "_" => ("_", Ord),
        "|" | "Vert" | "lVert" | "rVert" => ("‖", Ord),
        "vert" | "lvert" | "rvert" => ("|", Ord),
        "backslash" => ("\\", Ord),
        // Greek lowercase
        "alpha" => ("α", Ord),
        "beta" => ("β", Ord),
        "gamma" => ("γ", Ord),
        "delta" => ("δ", Ord),
        "epsilon" => ("ϵ", Ord),
        "varepsilon" => ("ε", Ord),
        "zeta" => ("ζ", Ord),
        "eta" => ("η", Ord),
        "theta" => ("θ", Ord),
        "vartheta" => ("ϑ", Ord),
        "iota" => ("ι", Ord),
        "kappa" => ("κ", Ord),
        "lambda" => ("λ", Ord),
        "mu" => ("μ", Ord),
        "nu" => ("ν", Ord),
        "xi" => ("ξ", Ord),
        "pi" => ("π", Ord),
        "varpi" => ("ϖ", Ord),
        "rho" => ("ρ", Ord),
        "varrho" => ("ϱ", Ord),
        "sigma" => ("σ", Ord),
        "varsigma" => ("ς", Ord),
        "tau" => ("τ", Ord),
        "upsilon" => ("υ", Ord),
        "phi" => ("ϕ", Ord),
        "varphi" => ("φ", Ord),
        "chi" => ("χ", Ord),
        "psi" => ("ψ", Ord),
        "omega" => ("ω", Ord),
        // Greek uppercase
        "Gamma" => ("Γ", Ord),
        "Delta" => ("Δ", Ord),
        "Theta" => ("Θ", Ord),
        "Lambda" => ("Λ", Ord),
        "Xi" => ("Ξ", Ord),
        "Pi" => ("Π", Ord),
        "Sigma" => ("Σ", Ord),
        "Upsilon" => ("Υ", Ord),
        "Phi" => ("Φ", Ord),
        "Psi" => ("Ψ", Ord),
        "Omega" => ("Ω", Ord),
        // Binary operators
        "pm" => ("±", Bin),
        "mp" => ("∓", Bin),
        "times" => ("×", Bin),
        "div" => ("÷", Bin),
        "cdot" => ("·", Bin),
        "ast" => ("∗", Bin),
        "star" => ("⋆", Bin),
        "circ" => ("∘", Bin),
        "bullet" => ("•", Bin),
        "oplus" => ("⊕", Bin),
        "ominus" => ("⊖", Bin),
        "otimes" => ("⊗", Bin),
        "odot" => ("⊙", Bin),
        "cup" => ("∪", Bin),
        "cap" => ("∩", Bin),
        "setminus" | "smallsetminus" => ("∖", Bin),
        "wedge" | "land" => ("∧", Bin),
        "vee" | "lor" => ("∨", Bin),
        "dagger" => ("†", Bin),
        "ddagger" => ("‡", Bin),
        // Relations
        "le" | "leq" => ("≤", Rel),
        "ge" | "geq" => ("≥", Rel),
        "ne" | "neq" => ("≠", Rel),
        "approx" => ("≈", Rel),
        "equiv" => ("≡", Rel),
        "sim" => ("∼", Rel),
        "simeq" => ("≃", Rel),
        "cong" => ("≅", Rel),
        "propto" => ("∝", Rel),
        "ll" => ("≪", Rel),
        "gg" => ("≫", Rel),
        "prec" => ("≺", Rel),
        "succ" => ("≻", Rel),
        "preceq" => ("⪯", Rel),
        "succeq" => ("⪰", Rel),
        "in" => ("∈", Rel),
        "notin" => ("∉", Rel),
        "ni" => ("∋", Rel),
        "subset" => ("⊂", Rel),
        "supset" => ("⊃", Rel),
        "subseteq" => ("⊆", Rel),
        "supseteq" => ("⊇", Rel),
        "nsubseteq" => ("⊈", Rel),
        "perp" => ("⊥", Rel),
        "parallel" => ("∥", Rel),
        "mid" => ("∣", Rel),
        "models" => ("⊨", Rel),
        "vdash" => ("⊢", Rel),
        "dashv" => ("⊣", Rel),
        "coloneqq" => ("≔", Rel),
        // Arrows
        "to" | "rightarrow" => ("→", Rel),
        "leftarrow" | "gets" => ("←", Rel),
        "leftrightarrow" => ("↔", Rel),
        "longrightarrow" => ("⟶", Rel),
        "longleftarrow" => ("⟵", Rel),
        "longleftrightarrow" => ("⟷", Rel),
        "Rightarrow" | "implies" => ("⇒", Rel),
        "Leftarrow" => ("⇐", Rel),
        "Leftrightarrow" | "iff" => ("⇔", Rel),
        "Longrightarrow" => ("⟹", Rel),
        "Longleftarrow" => ("⟸", Rel),
        "Longleftrightarrow" => ("⟺", Rel),
        "mapsto" => ("↦", Rel),
        "longmapsto" => ("⟼", Rel),
        "uparrow" => ("↑", Rel),
        "downarrow" => ("↓", Rel),
        "updownarrow" => ("↕", Rel),
        "nearrow" => ("↗", Rel),
        "searrow" => ("↘", Rel),
        "hookrightarrow" => ("↪", Rel),
        // Logic, sets, calculus & misc symbols
        "infty" => ("∞", Ord),
        "partial" => ("∂", Ord),
        "nabla" => ("∇", Ord),
        "forall" => ("∀", Ord),
        "exists" => ("∃", Ord),
        "nexists" => ("∄", Ord),
        "neg" | "lnot" => ("¬", Ord),
        "emptyset" => ("∅", Ord),
        "varnothing" => ("∅", Ord),
        "aleph" => ("ℵ", Ord),
        "hbar" => ("ℏ", Ord),
        "ell" => ("ℓ", Ord),
        "wp" => ("℘", Ord),
        "Re" => ("ℜ", Ord),
        "Im" => ("ℑ", Ord),
        "angle" => ("∠", Ord),
        "triangle" | "bigtriangleup" => ("△", Ord),
        "square" | "Box" => ("□", Ord),
        "diamond" => ("◇", Ord),
        "prime" => ("′", Ord),
        "degree" => ("°", Ord),
        "therefore" => ("∴", Rel),
        "because" => ("∵", Rel),
        "top" => ("⊤", Ord),
        "bot" => ("⊥", Ord),
        "dots" | "ldots" => ("…", Ord),
        "cdots" => ("⋯", Ord),
        "vdots" => ("⋮", Ord),
        "ddots" => ("⋱", Ord),
        "langle" => ("⟨", Open),
        "rangle" => ("⟩", Close),
        "lfloor" => ("⌊", Open),
        "rfloor" => ("⌋", Close),
        "lceil" => ("⌈", Open),
        "rceil" => ("⌉", Close),
        "imath" => ("ı", Ord),
        "jmath" => ("ȷ", Ord),
        _ => return None,
    })
}

fn map_font_variant(variant: FontVariant, text: &str, orig_style: Style) -> (String, Style) {
    match variant {
        FontVariant::Normal => (text.to_string(), orig_style),
        FontVariant::Upright => (text.to_string(), Style::Math),
        FontVariant::Bold => (text.to_string(), Style::Bold),
        FontVariant::Italic => (text.to_string(), Style::MathItalic),
        FontVariant::Mono => (text.to_string(), Style::Mono),
        FontVariant::Blackboard => {
            let mapped: String = text
                .chars()
                .map(|c| match c {
                    'C' => 'ℂ',
                    'H' => 'ℍ',
                    'N' => 'ℕ',
                    'P' => 'ℙ',
                    'Q' => 'ℚ',
                    'R' => 'ℝ',
                    'Z' => 'ℤ',
                    'A'..='Z' => char::from_u32(0x1D538 + (c as u32 - 'A' as u32)).unwrap_or(c),
                    '0'..='9' => char::from_u32(0x1D7D8 + (c as u32 - '0' as u32)).unwrap_or(c),
                    _ => c,
                })
                .collect();
            (mapped, Style::Math)
        }
        FontVariant::Calligraphic => {
            let mapped: String = text
                .chars()
                .map(|c| match c {
                    'B' => 'ℬ',
                    'E' => 'ℰ',
                    'F' => 'ℱ',
                    'H' => 'ℋ',
                    'I' => 'ℐ',
                    'L' => 'ℒ',
                    'M' => 'ℳ',
                    'R' => 'ℛ',
                    'A'..='Z' => char::from_u32(0x1D49C + (c as u32 - 'A' as u32)).unwrap_or(c),
                    _ => c,
                })
                .collect();
            (mapped, Style::Math)
        }
        FontVariant::Fraktur => {
            let mapped: String = text
                .chars()
                .map(|c| match c {
                    'C' => 'ℭ',
                    'H' => 'ℌ',
                    'I' => 'ℑ',
                    'R' => 'ℜ',
                    'Z' => 'ℨ',
                    'A'..='Z' => char::from_u32(0x1D504 + (c as u32 - 'A' as u32)).unwrap_or(c),
                    'a'..='z' => char::from_u32(0x1D51E + (c as u32 - 'a' as u32)).unwrap_or(c),
                    _ => c,
                })
                .collect();
            (mapped, Style::Math)
        }
    }
}

// ---------------------------------------------------------------------------
// TeX Box Layout & Flat Draw Operations
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum MathOp {
    Text { x: f32, y: f32, size: f32, style: Style, text: String },
    Rule { x: f32, y: f32, w: f32, h: f32 },
    Poly { pts: Vec<(f32, f32)>, width: f32 },
}

#[derive(Clone, Debug)]
pub struct MathBox {
    pub w: f32,
    pub ascent: f32,
    pub descent: f32,
    pub ops: Vec<MathOp>,
}

impl MathBox {
    fn empty() -> Self {
        MathBox { w: 0.0, ascent: 0.0, descent: 0.0, ops: Vec::new() }
    }

    fn shift(&mut self, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        for op in &mut self.ops {
            match op {
                MathOp::Text { x, y, .. } | MathOp::Rule { x, y, .. } => {
                    *x += dx;
                    *y += dy;
                }
                MathOp::Poly { pts, .. } => {
                    for (px, py) in pts {
                        *px += dx;
                        *py += dy;
                    }
                }
            }
        }
    }

    /// Uniformly scale the entire laid-out box (used when a display equation exceeds pane width).
    pub fn scale(&mut self, factor: f32) {
        if (factor - 1.0).abs() < 1e-4 {
            return;
        }
        self.w *= factor;
        self.ascent *= factor;
        self.descent *= factor;
        for op in &mut self.ops {
            match op {
                MathOp::Text { x, y, size, .. } => {
                    *x *= factor;
                    *y *= factor;
                    *size *= factor;
                }
                MathOp::Rule { x, y, w, h } => {
                    *x *= factor;
                    *y *= factor;
                    *w *= factor;
                    *h = (*h * factor).max(0.8);
                }
                MathOp::Poly { pts, width } => {
                    for (px, py) in pts {
                        *px *= factor;
                        *py *= factor;
                    }
                    *width = (*width * factor).max(0.8);
                }
            }
        }
    }

    /// Paint this laid-out math box with its origin `(0, baseline)` at `(ox, baseline_y)`.
    pub fn draw(&self, p: &mut Painter, ox: f32, baseline_y: f32, color: Rgb) {
        for op in &self.ops {
            match op {
                MathOp::Text { x, y, size, style, text } => {
                    p.text_styled(*style, text, ox + *x, baseline_y + *y, *size, color);
                }
                MathOp::Rule { x, y, w, h } => {
                    p.rect(Area::new(ox + *x, baseline_y + *y, *w, *h), 0.0, color, 0.92);
                }
                MathOp::Poly { pts, width } => {
                    let shifted: Vec<(f32, f32)> = pts.iter().map(|&(px, py)| (ox + px, baseline_y + py)).collect();
                    p.polyline(&shifted, *width, color, 0.94);
                }
            }
        }
    }
}

/// Parse and lay out a LaTeX math string into a ready-to-draw `MathBox`.
pub fn layout_math(src: &str, fonts: &Fonts, size: f32, display: bool) -> MathBox {
    let mut parser = Parser::new(src);
    let ast = parser.parse_seq(Stop::Eof);
    let mut ctx = Ctx { fonts, display, variant: FontVariant::Normal };
    ctx.layout(&ast, size)
}

struct Ctx<'a> {
    fonts: &'a Fonts,
    display: bool,
    variant: FontVariant,
}

impl Ctx<'_> {
    fn layout(&mut self, node: &Node, size: f32) -> MathBox {
        match node {
            Node::Seq(items) => self.layout_seq(items, size),
            Node::Space(em) => MathBox { w: (*em * size).max(0.0), ascent: 0.0, descent: 0.0, ops: Vec::new() },
            Node::Text(s) => {
                let w = self.fonts.width_styled(Style::Regular, s, size * 0.92);
                MathBox {
                    w,
                    ascent: size * 0.72,
                    descent: size * 0.20,
                    ops: vec![MathOp::Text { x: 0.0, y: 0.0, size: size * 0.92, style: Style::Regular, text: s.clone() }],
                }
            }
            Node::Symbol { text, style, kind, scale } => {
                let (mapped, st) = map_font_variant(self.variant, text, *style);
                let eff_scale = if *kind == AtomKind::Op && !self.display && *scale > 1.1 {
                    1.15
                } else {
                    *scale
                };
                let sz = size * eff_scale;
                let w = self.fonts.width_styled(st, &mapped, sz);
                // Center scaled big operators on math axis (-0.28 * size)
                let y_off = if *kind == AtomKind::Op && eff_scale > 1.1 {
                    let axis = -0.28 * size;
                    let glyph_mid = -0.34 * sz;
                    axis - glyph_mid
                } else {
                    0.0
                };
                let ascent = (sz * 0.74 - y_off).max(size * 0.70);
                let descent = (sz * 0.24 + y_off).max(size * 0.18);
                MathBox {
                    w,
                    ascent,
                    descent,
                    ops: vec![MathOp::Text { x: 0.0, y: y_off, size: sz, style: st, text: mapped }],
                }
            }
            Node::Styled { variant, body } => {
                let prev = self.variant;
                self.variant = *variant;
                let b = self.layout(body, size);
                self.variant = prev;
                b
            }
            Node::Script { base, sub, sup, limits } => self.layout_script(base, sub.as_deref(), sup.as_deref(), *limits, size),
            Node::Frac { num, den, bar, display_override } => self.layout_frac(num, den, *bar, *display_override, size),
            Node::Sqrt { index, body } => self.layout_sqrt(index.as_deref(), body, size),
            Node::Delim { left, right, body } => {
                let inner = self.layout(body, size);
                self.wrap_delims(inner, left, right, size)
            }
            Node::Accent { kind, body } => self.layout_accent(*kind, body, size),
            Node::OverUnder { over, under, body } => self.layout_over_under(over.as_deref(), under.as_deref(), body, size),
            Node::Matrix { rows, left, right, align_mode } => self.layout_matrix(rows, left, right, *align_mode, size),
        }
    }

    fn atom_kind(node: &Node) -> AtomKind {
        match node {
            Node::Symbol { kind, .. } => kind.clone(),
            Node::Script { base, .. } => Self::atom_kind(base),
            _ => AtomKind::Ord,
        }
    }

    fn layout_seq(&mut self, items: &[Node], size: f32) -> MathBox {
        if items.is_empty() {
            return MathBox::empty();
        }
        let mut x = 0.0f32;
        let mut ascent = 0.0f32;
        let mut descent = 0.0f32;
        let mut ops = Vec::new();
        let mut prev_kind: Option<AtomKind> = None;

        for (idx, item) in items.iter().enumerate() {
            let mut k = Self::atom_kind(item);
            // Treat leading unary +/- or one right after Open/Rel/Bin/Punct as Ord (no extra space)
            if k == AtomKind::Bin && matches!(prev_kind, None | Some(AtomKind::Open | AtomKind::Rel | AtomKind::Bin | AtomKind::Punct | AtomKind::Op)) {
                k = AtomKind::Ord;
            }
            let gap = if idx == 0 {
                0.0
            } else {
                match (prev_kind.as_ref(), &k) {
                    (_, AtomKind::Rel) | (Some(AtomKind::Rel), _) => size * 0.26,
                    (_, AtomKind::Bin) | (Some(AtomKind::Bin), _) => size * 0.20,
                    (Some(AtomKind::Punct), _) => size * 0.16,
                    (Some(AtomKind::Op | AtomKind::Func), AtomKind::Ord | AtomKind::Func) => size * 0.15,
                    _ => 0.0,
                }
            };
            x += gap;
            let mut b = self.layout(item, size);
            b.shift(x, 0.0);
            x += b.w;
            ascent = ascent.max(b.ascent);
            descent = descent.max(b.descent);
            ops.extend(b.ops);
            if !matches!(item, Node::Space(_)) {
                prev_kind = Some(k);
            }
        }
        MathBox { w: x, ascent, descent, ops }
    }

    fn layout_script(&mut self, base: &Node, sub: Option<&Node>, sup: Option<&Node>, limits: bool, size: f32) -> MathBox {
        let mut base_box = self.layout(base, size);
        let sc_sz = (size * 0.68).max(7.5);
        let prev_disp = self.display;
        self.display = false;
        let sub_box = sub.map(|n| self.layout(n, sc_sz));
        let sup_box = sup.map(|n| self.layout(n, sc_sz));
        self.display = prev_disp;

        // Display-mode limits stacked cleanly above & below big operators (\sum, \prod, \lim)
        if prev_disp && limits {
            let max_w = base_box
                .w
                .max(sub_box.as_ref().map_or(0.0, |b| b.w))
                .max(sup_box.as_ref().map_or(0.0, |b| b.w));
            let mut ops = Vec::new();
            let mut ascent = base_box.ascent;
            let mut descent = base_box.descent;

            base_box.shift((max_w - base_box.w) * 0.5, 0.0);
            ops.extend(base_box.ops);

            if let Some(mut sb) = sup_box {
                let gap = size * 0.16;
                let y = -(base_box.ascent + gap + sb.descent);
                sb.shift((max_w - sb.w) * 0.5, y);
                ascent = ascent.max(-y + sb.ascent);
                ops.extend(sb.ops);
            }
            if let Some(mut sb) = sub_box {
                let gap = size * 0.16;
                let y = base_box.descent + gap + sb.ascent;
                sb.shift((max_w - sb.w) * 0.5, y);
                descent = descent.max(y + sb.descent);
                ops.extend(sb.ops);
            }
            return MathBox { w: max_w, ascent, descent, ops };
        }

        // Side scripts (inline or integrals/variables)
        let mut ops = base_box.ops;
        let x_sc = base_box.w + size * 0.04;
        let mut extra_w = 0.0f32;
        let mut ascent = base_box.ascent;
        let mut descent = base_box.descent;

        if let Some(mut sb) = sup_box {
            let sup_y = -((base_box.ascent * 0.58).max(size * 0.42));
            let x_off = if matches!(base, Node::Symbol { style: Style::MathItalic, .. }) { size * 0.05 } else { 0.0 };
            sb.shift(x_sc + x_off, sup_y);
            ascent = ascent.max(-sup_y + sb.ascent);
            extra_w = extra_w.max(x_off + sb.w);
            ops.extend(sb.ops);
        }
        if let Some(mut sb) = sub_box {
            let sub_y = (base_box.descent * 0.65).max(size * 0.24);
            sb.shift(x_sc, sub_y);
            descent = descent.max(sub_y + sb.descent);
            extra_w = extra_w.max(sb.w);
            ops.extend(sb.ops);
        }
        MathBox { w: x_sc + extra_w, ascent, descent, ops }
    }

    fn layout_frac(&mut self, num: &Node, den: &Node, bar: bool, disp_ov: Option<bool>, size: f32) -> MathBox {
        let is_disp = disp_ov.unwrap_or(self.display);
        let child_sz = size * if is_disp { 0.88 } else { 0.72 };
        let prev = self.display;
        self.display = false;
        let mut nb = self.layout(num, child_sz);
        let mut db = self.layout(den, child_sz);
        self.display = prev;

        let pad_x = size * 0.12;
        let bar_w = nb.w.max(db.w) + pad_x * 2.0;
        let axis = -0.28 * size;
        let bar_h = (size * 0.058).max(0.95);
        let gap = size * if is_disp { 0.19 } else { 0.13 };

        let num_y = axis - bar_h * 0.5 - gap - nb.descent;
        let den_y = axis + bar_h * 0.5 + gap + db.ascent;

        nb.shift((bar_w - nb.w) * 0.5, num_y);
        db.shift((bar_w - db.w) * 0.5, den_y);

        let mut ops = Vec::new();
        ops.extend(nb.ops);
        if bar {
            ops.push(MathOp::Rule { x: 0.0, y: axis - bar_h * 0.5, w: bar_w, h: bar_h });
        }
        ops.extend(db.ops);

        let ascent = (-num_y + nb.ascent).max(size * 0.70);
        let descent = (den_y + db.descent).max(size * 0.22);
        let side = size * 0.08;
        let mut out = MathBox { w: bar_w + side * 2.0, ascent, descent, ops };
        out.shift(side, 0.0);
        out
    }

    fn layout_sqrt(&mut self, index: Option<&Node>, body: &Node, size: f32) -> MathBox {
        let mut inner = self.layout(body, size);
        let stroke = (size * 0.062).max(1.0);
        let top_pad = size * 0.16;
        let top_y = -(inner.ascent + top_pad);
        let bot_y = inner.descent + size * 0.06;
        let h = bot_y - top_y;
        let hook_w = (size * 0.56).max(h * 0.24).min(size * 0.85);

        let mut ops = Vec::new();
        let mut left_extra = 0.0f32;
        let mut ascent = -top_y + stroke;

        if let Some(idx_node) = index {
            let prev = self.display;
            self.display = false;
            let mut ib = self.layout(idx_node, (size * 0.58).max(7.0));
            self.display = prev;
            let iy = top_y + h * 0.48 - ib.descent;
            left_extra = (ib.w - hook_w * 0.35).max(0.0);
            ib.shift(left_extra - (ib.w - hook_w * 0.35).max(0.0), iy);
            ascent = ascent.max(-iy + ib.ascent);
            ops.extend(ib.ops);
        }

        let x0 = left_extra;
        let x_body = x0 + hook_w + size * 0.08;
        let x_end = x_body + inner.w + size * 0.08;
        let mid_y = top_y + h * 0.58;

        // Crisp vector radical sign (hook + valley + diagonal up + horizontal vinculum)
        ops.push(MathOp::Poly {
            pts: vec![
                (x0, mid_y),
                (x0 + hook_w * 0.22, mid_y - size * 0.08),
                (x0 + hook_w * 0.52, bot_y - stroke * 0.5),
                (x0 + hook_w, top_y + stroke * 0.5),
                (x_end, top_y + stroke * 0.5),
            ],
            width: stroke,
        });

        inner.shift(x_body, 0.0);
        ops.extend(inner.ops);
        MathBox { w: x_end + size * 0.05, ascent, descent: bot_y, ops }
    }

    fn wrap_delims(&self, mut inner: MathBox, left: &str, right: &str, size: f32) -> MathBox {
        let top = -inner.ascent.max(size * 0.72) - size * 0.06;
        let bot = inner.descent.max(size * 0.22) + size * 0.06;
        let mut ops = Vec::new();
        let mut x = 0.0f32;

        if !left.is_empty() {
            let (dw, dops) = self.draw_delim(left, top, bot, size);
            ops.extend(dops);
            x += dw + size * 0.06;
        }
        inner.shift(x, 0.0);
        x += inner.w;
        ops.extend(inner.ops);
        if !right.is_empty() {
            x += size * 0.06;
            let (dw, mut dops) = self.draw_delim(right, top, bot, size);
            for op in &mut dops {
                match op {
                    MathOp::Text { x: tx, .. } | MathOp::Rule { x: tx, .. } => *tx += x,
                    MathOp::Poly { pts, .. } => {
                        for (px, _) in pts {
                            *px += x;
                        }
                    }
                }
            }
            ops.extend(dops);
            x += dw;
        }
        MathBox { w: x, ascent: (-top).max(inner.ascent), descent: bot.max(inner.descent), ops }
    }

    fn draw_delim(&self, sym: &str, top: f32, bot: f32, size: f32) -> (f32, Vec<MathOp>) {
        let h = bot - top;
        let stroke = (size * 0.065).max(1.05);
        // Use crisp STIX glyph for normal height; smooth vector curve for tall expressions
        if h <= size * 1.45 && matches!(sym, "(" | ")" | "[" | "]" | "{" | "}" | "|" | "‖" | "⟨" | "⟩" | "⌊" | "⌋" | "⌈" | "⌉") {
            let w = self.fonts.width_styled(Style::Math, sym, size);
            return (w, vec![MathOp::Text { x: 0.0, y: 0.0, size, style: Style::Math, text: sym.into() }]);
        }
        let mid = (top + bot) * 0.5;
        match sym {
            "(" => {
                let w = (size * 0.34).min(h * 0.22).max(size * 0.24);
                let mut pts = Vec::with_capacity(13);
                for i in 0..=12 {
                    let t = i as f32 / 12.0; // 0..1
                    let s = 2.0 * t - 1.0; // -1..1
                    let px = w * 0.2 + w * 0.78 * s * s;
                    let py = top + h * t;
                    pts.push((px, py));
                }
                (w, vec![MathOp::Poly { pts, width: stroke }])
            }
            ")" => {
                let w = (size * 0.34).min(h * 0.22).max(size * 0.24);
                let mut pts = Vec::with_capacity(13);
                for i in 0..=12 {
                    let t = i as f32 / 12.0;
                    let s = 2.0 * t - 1.0;
                    let px = w * 0.8 - w * 0.78 * s * s;
                    let py = top + h * t;
                    pts.push((px, py));
                }
                (w, vec![MathOp::Poly { pts, width: stroke }])
            }
            "[" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(w, top), (w * 0.2, top), (w * 0.2, bot), (w, bot)], width: stroke }])
            }
            "]" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(0.0, top), (w * 0.8, top), (w * 0.8, bot), (0.0, bot)], width: stroke }])
            }
            "{" => {
                let w = size * 0.42;
                let r = (w * 0.42).min(h * 0.14);
                let pts = vec![
                    (w, top),
                    (w * 0.56, top + r * 0.3),
                    (w * 0.48, top + r),
                    (w * 0.48, mid - r),
                    (w * 0.38, mid - r * 0.25),
                    (w * 0.08, mid),
                    (w * 0.38, mid + r * 0.25),
                    (w * 0.48, mid + r),
                    (w * 0.48, bot - r),
                    (w * 0.56, bot - r * 0.3),
                    (w, bot),
                ];
                (w, vec![MathOp::Poly { pts, width: stroke }])
            }
            "}" => {
                let w = size * 0.42;
                let r = (w * 0.42).min(h * 0.14);
                let pts = vec![
                    (0.0, top),
                    (w * 0.44, top + r * 0.3),
                    (w * 0.52, top + r),
                    (w * 0.52, mid - r),
                    (w * 0.62, mid - r * 0.25),
                    (w * 0.92, mid),
                    (w * 0.62, mid + r * 0.25),
                    (w * 0.52, mid + r),
                    (w * 0.52, bot - r),
                    (w * 0.44, bot - r * 0.3),
                    (0.0, bot),
                ];
                (w, vec![MathOp::Poly { pts, width: stroke }])
            }
            "|" => {
                let w = size * 0.22;
                (w, vec![MathOp::Rule { x: w * 0.5 - stroke * 0.5, y: top, w: stroke, h }])
            }
            "‖" => {
                let w = size * 0.36;
                (
                    w,
                    vec![
                        MathOp::Rule { x: w * 0.28 - stroke * 0.5, y: top, w: stroke, h },
                        MathOp::Rule { x: w * 0.72 - stroke * 0.5, y: top, w: stroke, h },
                    ],
                )
            }
            "⟨" => {
                let w = size * 0.36;
                (w, vec![MathOp::Poly { pts: vec![(w * 0.9, top), (w * 0.12, mid), (w * 0.9, bot)], width: stroke }])
            }
            "⟩" => {
                let w = size * 0.36;
                (w, vec![MathOp::Poly { pts: vec![(w * 0.1, top), (w * 0.88, mid), (w * 0.1, bot)], width: stroke }])
            }
            "⌊" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(w * 0.2, top), (w * 0.2, bot), (w, bot)], width: stroke }])
            }
            "⌋" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(w * 0.8, top), (w * 0.8, bot), (0.0, bot)], width: stroke }])
            }
            "⌈" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(w, top), (w * 0.2, top), (w * 0.2, bot)], width: stroke }])
            }
            "⌉" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(0.0, top), (w * 0.8, top), (w * 0.8, bot)], width: stroke }])
            }
            _ => {
                let w = self.fonts.width_styled(Style::Math, sym, size);
                (w, vec![MathOp::Text { x: 0.0, y: 0.0, size, style: Style::Math, text: sym.into() }])
            }
        }
    }

    fn layout_accent(&mut self, kind: AccentKind, body: &Node, size: f32) -> MathBox {
        let b = self.layout(body, size);
        let stroke = (size * 0.062).max(0.95);
        let y_top = -(b.ascent + size * 0.12);
        let mut ops = b.ops;
        let mut ascent = b.ascent;
        let mut descent = b.descent;
        let w = b.w.max(size * 0.35);

        match kind {
            AccentKind::Bar | AccentKind::Overline => {
                ops.push(MathOp::Rule { x: 0.0, y: y_top, w, h: stroke });
                ascent = (-y_top + stroke + size * 0.05).max(ascent);
            }
            AccentKind::Underline => {
                let y_bot = b.descent + size * 0.10;
                ops.push(MathOp::Rule { x: 0.0, y: y_bot, w, h: stroke });
                descent = (y_bot + stroke + size * 0.04).max(descent);
            }
            AccentKind::Hat => {
                let tip = y_top - size * 0.15;
                ops.push(MathOp::Poly { pts: vec![(w * 0.12, y_top), (w * 0.50, tip), (w * 0.88, y_top)], width: stroke });
                ascent = (-tip + size * 0.06).max(ascent);
            }
            AccentKind::Vec => {
                let ay = y_top - size * 0.06;
                ops.push(MathOp::Poly { pts: vec![(w * 0.06, ay), (w * 0.94, ay)], width: stroke });
                ops.push(MathOp::Poly {
                    pts: vec![(w * 0.72, ay - size * 0.11), (w * 0.96, ay), (w * 0.72, ay + size * 0.11)],
                    width: stroke,
                });
                ascent = (-ay + size * 0.15).max(ascent);
            }
            AccentKind::Tilde => {
                let ay = y_top - size * 0.05;
                let amp = size * 0.07;
                ops.push(MathOp::Poly {
                    pts: vec![
                        (w * 0.08, ay + amp * 0.4),
                        (w * 0.32, ay - amp),
                        (w * 0.68, ay + amp),
                        (w * 0.92, ay - amp * 0.4),
                    ],
                    width: stroke,
                });
                ascent = (-ay + amp + size * 0.06).max(ascent);
            }
            AccentKind::Dot => {
                let r = (size * 0.085).max(1.3);
                ops.push(MathOp::Rule { x: w * 0.5 - r * 0.5, y: y_top - r, w: r, h: r });
                ascent = (-y_top + r + size * 0.05).max(ascent);
            }
            AccentKind::Ddot => {
                let r = (size * 0.08).max(1.2);
                ops.push(MathOp::Rule { x: w * 0.34 - r * 0.5, y: y_top - r, w: r, h: r });
                ops.push(MathOp::Rule { x: w * 0.66 - r * 0.5, y: y_top - r, w: r, h: r });
                ascent = (-y_top + r + size * 0.05).max(ascent);
            }
        }
        MathBox { w: b.w, ascent, descent, ops }
    }

    fn layout_over_under(&mut self, over: Option<&Node>, under: Option<&Node>, body: &Node, size: f32) -> MathBox {
        let mut bb = self.layout(body, size);
        let prev = self.display;
        self.display = false;
        let ob = over.map(|n| self.layout(n, (size * 0.68).max(7.5)));
        let ub = under.map(|n| self.layout(n, (size * 0.68).max(7.5)));
        self.display = prev;

        let max_w = bb
            .w
            .max(ob.as_ref().map_or(0.0, |x| x.w))
            .max(ub.as_ref().map_or(0.0, |x| x.w));
        let mut ops = Vec::new();
        let mut ascent = bb.ascent;
        let mut descent = bb.descent;
        bb.shift((max_w - bb.w) * 0.5, 0.0);
        ops.extend(bb.ops);
        if let Some(mut x) = ob {
            let y = -(bb.ascent + size * 0.14 + x.descent);
            x.shift((max_w - x.w) * 0.5, y);
            ascent = ascent.max(-y + x.ascent);
            ops.extend(x.ops);
        }
        if let Some(mut x) = ub {
            let y = bb.descent + size * 0.14 + x.ascent;
            x.shift((max_w - x.w) * 0.5, y);
            descent = descent.max(y + x.descent);
            ops.extend(x.ops);
        }
        MathBox { w: max_w, ascent, descent, ops }
    }

    fn layout_matrix(&mut self, rows: &[Vec<Node>], left: &str, right: &str, align_mode: MatrixAlign, size: f32) -> MathBox {
        if rows.is_empty() {
            return MathBox::empty();
        }
        let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        let cell_sz = if matches!(align_mode, MatrixAlign::Aligned) { size } else { size * 0.94 };
        let mut grid: Vec<Vec<MathBox>> = Vec::with_capacity(rows.len());
        let mut col_w = vec![0.0f32; ncols];
        let mut row_asc = Vec::with_capacity(rows.len());
        let mut row_desc = Vec::with_capacity(rows.len());

        for r in rows {
            let mut grow = Vec::with_capacity(r.len());
            let mut ra = cell_sz * 0.72;
            let mut rd = cell_sz * 0.24;
            for (ci, cell) in r.iter().enumerate() {
                let b = self.layout(cell, cell_sz);
                col_w[ci] = col_w[ci].max(b.w);
                ra = ra.max(b.ascent);
                rd = rd.max(b.descent);
                grow.push(b);
            }
            row_asc.push(ra);
            row_desc.push(rd);
            grid.push(grow);
        }

        let col_gap = match align_mode {
            MatrixAlign::Aligned => size * 0.25,
            MatrixAlign::Left => size * 0.85,
            MatrixAlign::Center => size * 0.75,
        };
        let row_gap = size * 0.34;
        let total_w: f32 = col_w.iter().sum::<f32>() + col_gap * ncols.saturating_sub(1) as f32;
        let total_h: f32 = row_asc.iter().zip(&row_desc).map(|(a, d)| a + d).sum::<f32>()
            + row_gap * rows.len().saturating_sub(1) as f32;

        // Center vertically around math axis (-0.28 * size)
        let axis = -0.28 * size;
        let mut cur_y = axis - total_h * 0.5;
        let mut ops = Vec::new();
        for (ri, rboxes) in grid.into_iter().enumerate() {
            let baseline = cur_y + row_asc[ri];
            let mut cx = 0.0f32;
            for (ci, mut b) in rboxes.into_iter().enumerate() {
                let cw = col_w[ci];
                let dx = match align_mode {
                    MatrixAlign::Center => (cw - b.w) * 0.5,
                    MatrixAlign::Left => 0.0,
                    MatrixAlign::Aligned => if ci % 2 == 0 { cw - b.w } else { 0.0 },
                };
                b.shift(cx + dx, baseline);
                ops.extend(b.ops);
                cx += cw + col_gap;
            }
            cur_y += row_asc[ri] + row_desc[ri] + row_gap;
        }

        let inner = MathBox {
            w: total_w,
            ascent: (total_h * 0.5 - axis).max(size * 0.72),
            descent: (total_h * 0.5 + axis).max(size * 0.24),
            ops,
        };
        self.wrap_delims(inner, left, right, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lays_out_fractions_radicals_integrals_and_matrices() {
        let fonts = Fonts::default();
        let samples = [
            r"E = mc^2",
            r"\int_0^\infty e^{-x^2}\,dx = \frac{\sqrt{\pi}}{2}",
            r"x = \frac{-b \pm \sqrt{b^2 - 4ac}}{2a}",
            r"\sum_{n=1}^{\infty} \frac{1}{n^2} = \frac{\pi^2}{6}",
            r"A = \begin{pmatrix} a & b \\ c & d \end{pmatrix}",
            r"f(x) = \begin{cases} x^2 & x \ge 0 \\ -x & x < 0 \end{cases}",
            r"\mathbb{R}^n \to \mathcal{L}(\hat{x}, \vec{v})",
        ];
        for s in samples {
            let b = layout_math(s, &fonts, 16.0, true);
            assert!(b.w > 10.0 && b.ascent > 5.0 && !b.ops.is_empty(), "failed layout on {s}");
        }
    }

    #[test]
    fn handles_malformed_or_deeply_nested_latex_gracefully() {
        let fonts = Fonts::default();
        let weird = [r"\frac{1}{", r"\sqrt[3]{", r"\left(\frac{a}{b}", r"\unknowncmd{x}", r"{{{{{{{{{{x}}}}}}}}}}"];
        for s in weird {
            let _ = layout_math(s, &fonts, 16.0, false);
        }
    }
}
