//! Fast, zero-dependency pure-Rust LaTeX math parser and TeX box-model renderer.
//!
//! Covers standard LaTeX math plus `amsmath`, `mathtools`, `amssymb`, `stmaryrd`,
//! `xcolor`, `cancel`, `physics`, `mhchem` (`\ce`), `siunitx` (`\SI`/`\num`/`\si`),
//! and document-wide `\newcommand` / `\def` / `\DeclareMathOperator` macros.

use crate::math_syms::{lookup_symbol, negate_symbol, parse_xcolor, si_unit_macro, AtomKind};
use crate::paint::{Area, Fonts, Painter, Rgb, Style};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Document-wide Macro Environment (\newcommand, \def, \DeclareMathOperator)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct MacroDef {
    arity: usize,
    body: Vec<Tok>,
}

#[derive(Clone, Default, Debug)]
pub struct MacroEnv {
    macros: HashMap<String, MacroDef>,
    /// Custom operators declared via `\DeclareMathOperator` (`(display_text, limits)`).
    operators: HashMap<String, (String, bool)>,
}

// ---------------------------------------------------------------------------
// AST
// ---------------------------------------------------------------------------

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccentKind {
    Hat,
    Check,
    Breve,
    Acute,
    Grave,
    Bar,
    Overline,
    Underline,
    Vec,
    OverLeftArrow,
    OverLeftRightArrow,
    UnderLeftArrow,
    UnderRightArrow,
    Tilde,
    Dot,
    Ddot,
    Dddot,
    Ddddot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BraceKind {
    Over,
    Under,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrowKind {
    Right,
    Left,
    LeftRight,
    DoubleRight,
    DoubleLeft,
    DoubleLeftRight,
    HookRight,
    HookLeft,
    MapsTo,
    Equal,
    Equilibrium,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CancelKind {
    Forward,
    Backward,
    Cross,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhantomKind {
    Both,
    Horiz,
    Vert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LapKind {
    Right,
    Left,
    Center,
}

#[derive(Clone, Debug)]
enum Node {
    Seq(Vec<Node>),
    Symbol { text: String, style: Style, kind: AtomKind, scale: f32 },
    Text(String),
    Space(f32), // in em
    Script { base: Box<Node>, sub: Option<Box<Node>>, sup: Option<Box<Node>>, limits: bool },
    Prescript { pre_sub: Option<Box<Node>>, pre_sup: Option<Box<Node>>, base: Box<Node> },
    Frac { num: Box<Node>, den: Box<Node>, bar: bool, bar_scale: f32, display_override: Option<bool> },
    Sqrt { index: Option<Box<Node>>, body: Box<Node> },
    Delim { left: String, right: String, body: Box<Node> },
    Accent { kind: AccentKind, body: Box<Node> },
    Brace { kind: BraceKind, body: Box<Node>, label: Option<Box<Node>> },
    OverUnder { over: Option<Box<Node>>, under: Option<Box<Node>>, body: Box<Node> },
    ExtArrow { kind: ArrowKind, above: Option<Box<Node>>, below: Option<Box<Node>> },
    Boxed { body: Box<Node>, border: Option<Rgb>, fill: Option<Rgb> },
    Cancel { kind: CancelKind, body: Box<Node>, to: Option<Box<Node>> },
    Color { color: Rgb, body: Box<Node> },
    Scale { factor: f32, body: Box<Node> },
    Phantom { kind: PhantomKind, body: Box<Node> },
    Smash(Box<Node>),
    Lap { kind: LapKind, body: Box<Node> },
    Not(Box<Node>),
    Matrix {
        rows: Vec<Vec<Node>>,
        left: String,
        right: String,
        cols: Vec<ColAlign>,
        /// Vertical bar positions (0 = before col 0, k = between col k-1 and k, ncols = after last).
        vbars: Vec<usize>,
        /// Horizontal rule positions (0 = above row 0, r = between row r-1 and r, nrows = below last).
        hlines: Vec<usize>,
        small: bool,
        tight: bool,
        aligned_pairs: bool,
    },
    Styled { variant: FontVariant, body: Box<Node> },
}

// ---------------------------------------------------------------------------
// Lexer & Recursive-Descent Parser (with Macro Expansion)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Eof,
    RBrace,
    RBracket,
    Right,
    Cell,
    RParen,
    Pipe,
}

struct Parser<'m> {
    toks: Vec<Tok>,
    pos: usize,
    depth: u32,
    macro_expansions: u32,
    macros: &'m mut MacroEnv,
    tag: Option<String>,
}

impl<'m> Parser<'m> {
    fn new(src: &str, macros: &'m mut MacroEnv) -> Self {
        Parser { toks: tokenize(src), pos: 0, depth: 0, macro_expansions: 0, macros, tag: None }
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

    fn consume_star(&mut self) -> bool {
        if matches!(self.peek(), Some(Tok::Char('*'))) {
            self.next();
            true
        } else {
            false
        }
    }

    /// Capture one balanced token group (either `{...}` without outer braces, or single token).
    fn capture_arg_toks(&mut self) -> Vec<Tok> {
        if self.peek() == Some(&Tok::LBrace) {
            self.next();
            let mut out = Vec::new();
            let mut depth = 1usize;
            while let Some(t) = self.next_raw() {
                match t {
                    Tok::LBrace => {
                        depth += 1;
                        out.push(t);
                    }
                    Tok::RBrace => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                        out.push(t);
                    }
                    _ => out.push(t),
                }
            }
            out
        } else {
            self.next().into_iter().collect()
        }
    }

    fn expand_macro(&mut self, name: &str) -> bool {
        if self.macro_expansions >= 256 {
            return false;
        }
        let Some(def) = self.macros.macros.get(name).cloned() else { return false };
        let mut args = Vec::with_capacity(def.arity);
        for _ in 0..def.arity {
            args.push(self.capture_arg_toks());
        }
        let mut expanded = Vec::with_capacity(def.body.len() + 8);
        let mut i = 0;
        while i < def.body.len() {
            if matches!(def.body[i], Tok::Char('#')) {
                if let Some(Tok::Char(d)) = def.body.get(i + 1) {
                    if let Some(idx) = d.to_digit(10).and_then(|v| v.checked_sub(1)) {
                        if let Some(arg) = args.get(idx as usize) {
                            expanded.extend(arg.iter().cloned());
                            i += 2;
                            continue;
                        }
                    }
                }
            }
            expanded.push(def.body[i].clone());
            i += 1;
        }
        self.toks.splice(self.pos..self.pos, expanded);
        self.macro_expansions += 1;
        true
    }

    fn parse_seq(&mut self, stop_at: Stop) -> Node {
        if self.depth > 56 {
            return Node::Seq(Vec::new());
        }
        self.depth += 1;
        let mut items = Vec::new();
        let mut active_color: Option<Rgb> = None;

        while let Some(tok) = self.peek().cloned() {
            match (&tok, stop_at) {
                (Tok::RBrace, Stop::RBrace) => {
                    self.next();
                    break;
                }
                (Tok::RBracket, Stop::RBracket) => {
                    self.next();
                    break;
                }
                (Tok::Char(')'), Stop::RParen) => {
                    self.next();
                    break;
                }
                (Tok::Char('|'), Stop::Pipe) => {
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
            // Handle `\color{red}` scoping to the remainder of the current group/sequence
            if let Tok::Cmd(c) = &tok {
                if c == "color" {
                    self.next();
                    let col_name = self.parse_raw_braced();
                    if let Some(rgb) = parse_xcolor(&col_name) {
                        active_color = Some(rgb);
                    }
                    continue;
                }
            }
            if let Some(mut n) = self.parse_scripted() {
                if let Some(c) = active_color {
                    n = Node::Color { color: c, body: Box::new(n) };
                }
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

        // Attach superscript/subscript directly to \overbrace / \underbrace label!
        if let Node::Brace { kind, body, ref mut label } = base {
            if kind == BraceKind::Over && sup.is_some() && label.is_none() {
                let lbl = sup.take().map(Box::new);
                base = Node::Brace { kind, body, label: lbl };
            } else if kind == BraceKind::Under && sub.is_some() && label.is_none() {
                let lbl = sub.take().map(Box::new);
                base = Node::Brace { kind, body, label: lbl };
            } else {
                base = Node::Brace { kind, body, label: label.take() };
            }
        }

        if sub.is_some() || sup.is_some() {
            let default_limits = matches!(
                &base,
                Node::Symbol { kind: AtomKind::Op, text, .. }
                if !text.starts_with('∫') && !text.starts_with('∬') && !text.starts_with('∭') && !text.starts_with('∮')
            );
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

    fn parse_opt_arg(&mut self) -> Option<Node> {
        if self.peek() == Some(&Tok::LBracket) {
            self.next();
            Some(self.parse_seq(Stop::RBracket))
        } else {
            None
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
                Tok::LBrace => {
                    depth += 1;
                    out.push('{');
                }
                Tok::RBrace => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push('}');
                }
                Tok::Space => out.push(' '),
                Tok::Char(c) => out.push(c),
                Tok::Cmd(c) => {
                    if matches!(c.as_str(), " " | "," | ":" | ";" | ">" | "thinspace" | "enspace") {
                        out.push(' ');
                    } else if c == "!" {
                        // negative thin space in raw text -> ignore
                    } else if let Some((sym, _, _)) = lookup_symbol(&c) {
                        out.push_str(sym);
                    } else {
                        out.push('\\');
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
                "llbracket" | "lBrack" => "⟦".into(),
                "rrbracket" | "rBrack" => "⟧".into(),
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
            Tok::RBrace | Tok::Amp | Tok::Newline | Tok::Space => None,
            Tok::LBracket => Some(Node::Symbol { text: "[".into(), style: Style::Math, kind: AtomKind::Open, scale: 1.0 }),
            Tok::RBracket => Some(Node::Symbol { text: "]".into(), style: Style::Math, kind: AtomKind::Close, scale: 1.0 }),
            Tok::Caret | Tok::Underscore => Some(Node::Space(0.0)),
            Tok::Char(c) => Some(char_node(c)),
            Tok::Cmd(cmd) => Some(self.parse_cmd(&cmd)),
        }
    }

    fn parse_cmd(&mut self, cmd: &str) -> Node {
        // User-defined macros take priority (except macro-defining commands themselves)
        if !matches!(cmd, "newcommand" | "renewcommand" | "providecommand" | "def" | "DeclareMathOperator") {
            if self.expand_macro(cmd) {
                return self.parse_atom().unwrap_or_else(|| Node::Space(0.0));
            }
            if let Some((txt, limits)) = self.macros.operators.get(cmd).cloned() {
                return Node::Symbol {
                    text: txt,
                    style: Style::Math,
                    kind: if limits { AtomKind::Op } else { AtomKind::Func },
                    scale: 1.0,
                };
            }
        }

        match cmd {
            // --- Macro definitions (\newcommand, \def, \DeclareMathOperator) ---
            "newcommand" | "renewcommand" | "providecommand" => {
                let _ = self.consume_star();
                let name_toks = self.capture_arg_toks();
                let name = name_toks.into_iter().find_map(|t| match t {
                    Tok::Cmd(s) => Some(s),
                    _ => None,
                });
                let arity = if self.peek() == Some(&Tok::LBracket) {
                    self.next();
                    let mut num = String::new();
                    while let Some(t) = self.next() {
                        match t {
                            Tok::RBracket => break,
                            Tok::Char(c) => num.push(c),
                            _ => {}
                        }
                    }
                    num.trim().parse::<usize>().unwrap_or(0).min(9)
                } else {
                    0
                };
                // Skip optional default arg `[default]` if present
                if self.peek() == Some(&Tok::LBracket) {
                    self.next();
                    let _ = self.parse_seq(Stop::RBracket);
                }
                let body = self.capture_arg_toks();
                if let Some(n) = name {
                    if cmd != "providecommand" || !self.macros.macros.contains_key(&n) {
                        self.macros.macros.insert(n, MacroDef { arity, body });
                    }
                }
                Node::Space(0.0)
            }
            "def" => {
                let name = match self.next() {
                    Some(Tok::Cmd(s)) => Some(s),
                    _ => None,
                };
                let mut arity = 0usize;
                while let Some(tok) = self.peek() {
                    if *tok == Tok::LBrace {
                        break;
                    }
                    if *tok == Tok::Char('#') {
                        self.next();
                        if let Some(Tok::Char(d)) = self.next() {
                            if let Some(v) = d.to_digit(10) {
                                arity = arity.max(v as usize).min(9);
                            }
                        }
                    } else {
                        self.next();
                    }
                }
                let body = self.capture_arg_toks();
                if let Some(n) = name {
                    self.macros.macros.insert(n, MacroDef { arity, body });
                }
                Node::Space(0.0)
            }
            "DeclareMathOperator" => {
                let limits = self.consume_star();
                let name_toks = self.capture_arg_toks();
                let name = name_toks.into_iter().find_map(|t| match t {
                    Tok::Cmd(s) => Some(s),
                    _ => None,
                });
                let text = self.parse_raw_braced();
                if let Some(n) = name {
                    self.macros.operators.insert(n, (text, limits));
                }
                Node::Space(0.0)
            }

            // --- Equation tag ---
            "tag" => {
                let star = self.consume_star();
                let t = self.parse_raw_braced();
                self.tag = Some(if star { t } else { format!("({t})") });
                Node::Space(0.0)
            }

            // --- Fractions, binomials & \genfrac ---
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let num = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let den = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let disp = match cmd {
                    "dfrac" | "cfrac" => Some(true),
                    "tfrac" => Some(false),
                    _ => None,
                };
                Node::Frac { num: Box::new(num), den: Box::new(den), bar: true, bar_scale: 1.0, display_override: disp }
            }
            "binom" | "dbinom" | "tbinom" => {
                let num = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let den = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let disp = match cmd {
                    "dbinom" => Some(true),
                    "tbinom" => Some(false),
                    _ => None,
                };
                let frac = Node::Frac { num: Box::new(num), den: Box::new(den), bar: false, bar_scale: 0.0, display_override: disp };
                Node::Delim { left: "(".into(), right: ")".into(), body: Box::new(frac) }
            }
            "genfrac" => {
                let left = self.parse_raw_braced();
                let right = self.parse_raw_braced();
                let thick_s = self.parse_raw_braced();
                let style_s = self.parse_raw_braced();
                let num = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let den = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let bar = !thick_s.trim().starts_with('0');
                let disp = match style_s.trim() {
                    "0" => Some(true),
                    "1" | "2" | "3" => Some(false),
                    _ => None,
                };
                let frac = Node::Frac { num: Box::new(num), den: Box::new(den), bar, bar_scale: 1.0, display_override: disp };
                if left.is_empty() && right.is_empty() {
                    frac
                } else {
                    Node::Delim { left, right, body: Box::new(frac) }
                }
            }

            // --- Radicals ---
            "sqrt" => {
                let index = self.parse_opt_arg().map(Box::new);
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Sqrt { index, body: Box::new(body) }
            }

            // --- Scaling delimiters ---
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
            "middle" => {
                let d = self.parse_delim_token();
                Node::Symbol { text: d, style: Style::Math, kind: AtomKind::Rel, scale: 1.25 }
            }
            "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "Bigl" | "Bigr" | "biggl" | "biggr" | "Biggl" | "Biggr" | "bigm" | "Bigm" | "biggm" | "Biggm" => {
                let scale = match cmd {
                    "big" | "bigl" | "bigr" | "bigm" => 1.2,
                    "Big" | "Bigl" | "Bigr" | "Bigm" => 1.45,
                    "bigg" | "biggl" | "biggr" | "biggm" => 1.75,
                    _ => 2.05,
                };
                let d = self.parse_delim_token();
                Node::Symbol { text: d, style: Style::Math, kind: AtomKind::Ord, scale }
            }

            // --- Overbrace / Underbrace ---
            "overbrace" => {
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Brace { kind: BraceKind::Over, body: Box::new(body), label: None }
            }
            "underbrace" => {
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Brace { kind: BraceKind::Under, body: Box::new(body), label: None }
            }

            // --- Extensible arrows (amsmath / mathtools) ---
            "xrightarrow" | "xleftarrow" | "xleftrightarrow" | "xRightarrow" | "xLeftarrow"
            | "xLeftrightarrow" | "xhookrightarrow" | "xhookleftarrow" | "xmapsto" | "xlongequal" => {
                let below = self.parse_opt_arg().map(Box::new);
                let above = self.parse_arg().map(Box::new);
                let kind = match cmd {
                    "xrightarrow" => ArrowKind::Right,
                    "xleftarrow" => ArrowKind::Left,
                    "xleftrightarrow" => ArrowKind::LeftRight,
                    "xRightarrow" => ArrowKind::DoubleRight,
                    "xLeftarrow" => ArrowKind::DoubleLeft,
                    "xLeftrightarrow" => ArrowKind::DoubleLeftRight,
                    "xhookrightarrow" => ArrowKind::HookRight,
                    "xhookleftarrow" => ArrowKind::HookLeft,
                    "xmapsto" => ArrowKind::MapsTo,
                    _ => ArrowKind::Equal,
                };
                Node::ExtArrow { kind, above, below }
            }

            // --- Boxed, Color & Cancel ---
            "boxed" => {
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Boxed { body: Box::new(body), border: None, fill: None }
            }
            "textcolor" => {
                let col_name = self.parse_raw_braced();
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                if let Some(c) = parse_xcolor(&col_name) {
                    Node::Color { color: c, body: Box::new(body) }
                } else {
                    body
                }
            }
            "colorbox" => {
                let bg = parse_xcolor(&self.parse_raw_braced());
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Boxed { body: Box::new(body), border: None, fill: bg }
            }
            "fcolorbox" => {
                let border = parse_xcolor(&self.parse_raw_braced());
                let fill = parse_xcolor(&self.parse_raw_braced());
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Boxed { body: Box::new(body), border, fill }
            }
            "cancel" | "bcancel" | "xcancel" => {
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let kind = match cmd {
                    "bcancel" => CancelKind::Backward,
                    "xcancel" => CancelKind::Cross,
                    _ => CancelKind::Forward,
                };
                Node::Cancel { kind, body: Box::new(body), to: None }
            }
            "cancelto" => {
                let to = self.parse_arg().map(Box::new);
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Cancel { kind: CancelKind::Forward, body: Box::new(body), to }
            }

            // --- Substacks, Prescripts & Sidesets ---
            "substack" => {
                let inner_toks = self.capture_arg_toks();
                self.parse_matrix_from_toks(inner_toks, "", "", vec![ColAlign::Center], vec![], true, true, false)
            }
            "prescript" => {
                let sup = self.parse_arg().map(Box::new);
                let sub = self.parse_arg().map(Box::new);
                let base = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Prescript { pre_sub: sub, pre_sup: sup, base: Box::new(base) }
            }
            "sideset" => {
                let left = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let right = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let op = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Seq(vec![left, op, right])
            }

            // --- Phantom, Smash, Lap, Not ---
            "phantom" => Node::Phantom { kind: PhantomKind::Both, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "hphantom" => Node::Phantom { kind: PhantomKind::Horiz, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "vphantom" => Node::Phantom { kind: PhantomKind::Vert, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "smash" => {
                let _ = self.parse_opt_arg();
                Node::Smash(Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))))
            }
            "rlap" | "mathrlap" => Node::Lap { kind: LapKind::Right, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "llap" | "mathllap" => Node::Lap { kind: LapKind::Left, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "clap" | "mathclap" => Node::Lap { kind: LapKind::Center, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "not" => {
                let target = self.parse_atom().unwrap_or_else(|| Node::Space(0.0));
                if let Node::Symbol { text, style, kind, scale } = &target {
                    if let Some(neg) = negate_symbol(text) {
                        return Node::Symbol { text: neg.into(), style: *style, kind: *kind, scale: *scale };
                    }
                }
                Node::Not(Box::new(target))
            }

            // --- Environments (matrices, array + | + \hline, cases, rcases, aligned, subarray) ---
            "begin" => {
                let env = self.parse_raw_braced();
                let mut col_aligns = Vec::new();
                let mut vbars = Vec::new();
                if matches!(env.as_str(), "array" | "subarray") && self.peek() == Some(&Tok::LBrace) {
                    let spec = self.parse_raw_braced();
                    for ch in spec.chars() {
                        match ch {
                            'l' => col_aligns.push(ColAlign::Left),
                            'c' => col_aligns.push(ColAlign::Center),
                            'r' => col_aligns.push(ColAlign::Right),
                            '|' => vbars.push(col_aligns.len()),
                            _ => {}
                        }
                    }
                }
                let mut rows: Vec<Vec<Node>> = Vec::new();
                let mut cur_row: Vec<Node> = Vec::new();
                let mut hlines: Vec<usize> = Vec::new();
                while self.peek().is_some() {
                    while matches!(self.peek(), Some(Tok::Cmd(c)) if c == "hline" || c == "hdashline" || c == "midrule" || c == "toprule" || c == "bottomrule") {
                        self.next();
                        hlines.push(rows.len());
                    }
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
                let env_base = env.trim_end_matches('*');
                let (left, right, small, tight, aligned_pairs, default_align) = match env_base {
                    "pmatrix" => ("(", ")", false, false, false, ColAlign::Center),
                    "bmatrix" => ("[", "]", false, false, false, ColAlign::Center),
                    "Bmatrix" => ("{", "}", false, false, false, ColAlign::Center),
                    "vmatrix" => ("|", "|", false, false, false, ColAlign::Center),
                    "Vmatrix" => ("‖", "‖", false, false, false, ColAlign::Center),
                    "smallmatrix" => ("", "", true, true, false, ColAlign::Center),
                    "cases" | "dcases" => ("{", "", false, false, false, ColAlign::Left),
                    "rcases" | "drcases" => ("", "}", false, false, false, ColAlign::Left),
                    "aligned" | "align" | "alignat" | "flalign" | "eqnarray" | "split" => ("", "", false, false, true, ColAlign::Right),
                    "subarray" => ("", "", true, true, false, ColAlign::Center),
                    _ => ("", "", false, false, false, ColAlign::Center),
                };
                if col_aligns.is_empty() {
                    col_aligns.push(default_align);
                }
                Node::Matrix {
                    rows,
                    left: left.into(),
                    right: right.into(),
                    cols: col_aligns,
                    vbars,
                    hlines,
                    small,
                    tight,
                    aligned_pairs,
                }
            }
            "end" => {
                let _ = self.parse_raw_braced();
                Node::Space(0.0)
            }
            "hline" | "hdashline" => Node::Space(0.0),

            // --- Accents & decorations ---
            "hat" | "widehat" => Node::Accent { kind: AccentKind::Hat, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "check" | "widecheck" => Node::Accent { kind: AccentKind::Check, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "breve" => Node::Accent { kind: AccentKind::Breve, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "acute" => Node::Accent { kind: AccentKind::Acute, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "grave" => Node::Accent { kind: AccentKind::Grave, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "bar" => Node::Accent { kind: AccentKind::Bar, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "overline" => Node::Accent { kind: AccentKind::Overline, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "underline" => Node::Accent { kind: AccentKind::Underline, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "vec" | "overrightarrow" => Node::Accent { kind: AccentKind::Vec, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "overleftarrow" => Node::Accent { kind: AccentKind::OverLeftArrow, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "overleftrightarrow" => Node::Accent { kind: AccentKind::OverLeftRightArrow, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "underleftarrow" => Node::Accent { kind: AccentKind::UnderLeftArrow, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "underrightarrow" => Node::Accent { kind: AccentKind::UnderRightArrow, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "tilde" | "widetilde" => Node::Accent { kind: AccentKind::Tilde, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "dot" => Node::Accent { kind: AccentKind::Dot, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "ddot" => Node::Accent { kind: AccentKind::Ddot, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "dddot" => Node::Accent { kind: AccentKind::Dddot, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "ddddot" => Node::Accent { kind: AccentKind::Ddddot, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "overset" | "stackrel" => {
                let over = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::OverUnder { over: Some(Box::new(over)), under: None, body: Box::new(body) }
            }
            "underset" => {
                let under = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let body = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::OverUnder { over: None, under: Some(Box::new(under)), body: Box::new(body) }
            }

            // --- physics package ---
            "bra" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Delim { left: "⟨".into(), right: "|".into(), body: Box::new(a) }
            }
            "ket" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Delim { left: "|".into(), right: "⟩".into(), body: Box::new(a) }
            }
            "braket" | "ip" => {
                let _ = self.consume_star();
                let first_toks = self.capture_arg_toks();
                let has_bar = first_toks.iter().any(|t| matches!(t, Tok::Char('|')));
                if has_bar || self.peek() != Some(&Tok::LBrace) {
                    let body = self.parse_sub_toks(first_toks);
                    Node::Delim { left: "⟨".into(), right: "⟩".into(), body: Box::new(body) }
                } else {
                    let a = self.parse_sub_toks(first_toks);
                    let b = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                    let bar = Node::Symbol { text: "|".into(), style: Style::Math, kind: AtomKind::Rel, scale: 1.0 };
                    Node::Delim { left: "⟨".into(), right: "⟩".into(), body: Box::new(Node::Seq(vec![a, bar, b])) }
                }
            }
            "mel" | "matrixel" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let m = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let b = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let bar = || Node::Symbol { text: "|".into(), style: Style::Math, kind: AtomKind::Rel, scale: 1.0 };
                Node::Delim { left: "⟨".into(), right: "⟩".into(), body: Box::new(Node::Seq(vec![a, bar(), m, bar(), b])) }
            }
            "dyad" | "op" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let b = if self.peek() == Some(&Tok::LBrace) {
                    self.parse_arg().unwrap_or_else(|| a.clone())
                } else {
                    a.clone()
                };
                Node::Seq(vec![
                    Node::Delim { left: "|".into(), right: "⟩".into(), body: Box::new(a) },
                    Node::Delim { left: "⟨".into(), right: "|".into(), body: Box::new(b) },
                ])
            }
            "expval" | "ev" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Delim { left: "⟨".into(), right: "⟩".into(), body: Box::new(a) }
            }
            "abs" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Delim { left: "|".into(), right: "|".into(), body: Box::new(a) }
            }
            "norm" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Delim { left: "‖".into(), right: "‖".into(), body: Box::new(a) }
            }
            "eval" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Delim { left: String::new(), right: "|".into(), body: Box::new(a) }
            }
            "order" => {
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Seq(vec![
                    Node::Styled { variant: FontVariant::Calligraphic, body: Box::new(char_node('O')) },
                    Node::Delim { left: "(".into(), right: ")".into(), body: Box::new(a) },
                ])
            }
            "comm" => {
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let b = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Delim { left: "[".into(), right: "]".into(), body: Box::new(Node::Seq(vec![a, char_node(','), b])) }
            }
            "acomm" | "pb" => {
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let b = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Delim { left: "{".into(), right: "}".into(), body: Box::new(Node::Seq(vec![a, char_node(','), b])) }
            }
            "dv" | "pdv" | "fdv" => {
                let _ = self.consume_star();
                let order = self.parse_opt_arg();
                let first = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                let sym = match cmd {
                    "pdv" => Node::Symbol { text: "∂".into(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 },
                    "fdv" => Node::Symbol { text: "δ".into(), style: Style::MathItalic, kind: AtomKind::Ord, scale: 1.0 },
                    _ => Node::Symbol { text: "d".into(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 },
                };
                if self.peek() != Some(&Tok::LBrace) {
                    // \dv{x} -> d/dx
                    let num = match order.clone() {
                        Some(n) => Node::Script { base: Box::new(sym.clone()), sub: None, sup: Some(Box::new(n)), limits: false },
                        None => sym.clone(),
                    };
                    let den = match order {
                        Some(n) => Node::Seq(vec![sym, Node::Script { base: Box::new(first), sub: None, sup: Some(Box::new(n)), limits: false }]),
                        None => Node::Seq(vec![sym, first]),
                    };
                    Node::Frac { num: Box::new(num), den: Box::new(den), bar: true, bar_scale: 1.0, display_override: None }
                } else {
                    let second = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                    if cmd == "pdv" && self.peek() == Some(&Tok::LBrace) {
                        // Mixed partial \pdv{f}{x}{y}
                        let third = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                        let d2 = Node::Script { base: Box::new(sym.clone()), sub: None, sup: Some(Box::new(char_node('2'))), limits: false };
                        let num = Node::Seq(vec![d2, first]);
                        let den = Node::Seq(vec![sym.clone(), second, Node::Space(0.1), sym, third]);
                        Node::Frac { num: Box::new(num), den: Box::new(den), bar: true, bar_scale: 1.0, display_override: None }
                    } else {
                        let d_num = match order.clone() {
                            Some(n) => Node::Script { base: Box::new(sym.clone()), sub: None, sup: Some(Box::new(n)), limits: false },
                            None => sym.clone(),
                        };
                        let num = Node::Seq(vec![d_num, first]);
                        let den = match order {
                            Some(n) => Node::Seq(vec![sym, Node::Script { base: Box::new(second), sub: None, sup: Some(Box::new(n)), limits: false }]),
                            None => Node::Seq(vec![sym, second]),
                        };
                        Node::Frac { num: Box::new(num), den: Box::new(den), bar: true, bar_scale: 1.0, display_override: None }
                    }
                }
            }
            "dd" => Node::Seq(vec![Node::Space(0.14), Node::Symbol { text: "d".into(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 }]),
            "vb" | "va" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Styled { variant: FontVariant::Bold, body: Box::new(a) }
            }
            "vu" => {
                let _ = self.consume_star();
                let a = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Accent { kind: AccentKind::Hat, body: Box::new(Node::Styled { variant: FontVariant::Bold, body: Box::new(a) }) }
            }
            "curl" => Node::Seq(vec![
                Node::Symbol { text: "∇".into(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 },
                Node::Symbol { text: "×".into(), style: Style::Math, kind: AtomKind::Bin, scale: 1.0 },
            ]),
            "qty" => {
                // Disambiguate siunitx `\qty{9.8}{m/s^2}` vs physics `\qty(...)` / `\qty[...]` / `\qty|...|`
                match self.peek() {
                    Some(Tok::Char('(')) => {
                        self.next();
                        let b = self.parse_seq(Stop::RParen);
                        Node::Delim { left: "(".into(), right: ")".into(), body: Box::new(b) }
                    }
                    Some(Tok::LBracket) => {
                        self.next();
                        let b = self.parse_seq(Stop::RBracket);
                        Node::Delim { left: "[".into(), right: "]".into(), body: Box::new(b) }
                    }
                    Some(Tok::Char('|')) => {
                        self.next();
                        let b = self.parse_seq(Stop::Pipe);
                        Node::Delim { left: "|".into(), right: "|".into(), body: Box::new(b) }
                    }
                    Some(Tok::LBrace) => {
                        let first = self.parse_raw_braced();
                        if self.peek() == Some(&Tok::LBrace) {
                            let unit = self.parse_raw_braced();
                            format_si_qty(&first, &unit)
                        } else {
                            let b = self.parse_sub_toks(tokenize(&first));
                            Node::Delim { left: "{".into(), right: "}".into(), body: Box::new(b) }
                        }
                    }
                    _ => Node::Space(0.0),
                }
            }

            // --- mhchem (`\ce{...}`) ---
            "ce" => {
                let raw = self.parse_raw_braced();
                parse_mhchem(&raw)
            }

            // --- siunitx (`\SI`, `\si`, `\unit`, `\num`) ---
            "SI" => {
                let val = self.parse_raw_braced();
                let unit = self.parse_raw_braced();
                format_si_qty(&val, &unit)
            }
            "si" | "unit" => {
                let unit = self.parse_raw_braced();
                format_si_unit(&unit)
            }
            "num" => {
                let val = self.parse_raw_braced();
                format_si_num(&val)
            }

            // --- Text & font styles ---
            "text" | "textrm" | "mbox" | "hbox" | "intertext" | "shortintertext" => Node::Text(self.parse_raw_braced()),
            "operatorname" => {
                let limits = self.consume_star();
                let txt = self.parse_raw_braced();
                Node::Symbol { text: txt, style: Style::Math, kind: if limits { AtomKind::Op } else { AtomKind::Func }, scale: 1.0 }
            }
            "mathrm" | "rm" | "mathsf" | "sf" | "textsf" => Node::Styled { variant: FontVariant::Upright, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathbf" | "textbf" | "boldsymbol" | "bm" | "bf" | "symbf" => Node::Styled { variant: FontVariant::Bold, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathit" | "textit" | "it" => Node::Styled { variant: FontVariant::Italic, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathbb" | "Bbb" => Node::Styled { variant: FontVariant::Blackboard, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathcal" | "mathscr" | "cal" => Node::Styled { variant: FontVariant::Calligraphic, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathfrak" | "frak" => Node::Styled { variant: FontVariant::Fraktur, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            "mathtt" | "texttt" | "tt" => Node::Styled { variant: FontVariant::Mono, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()))) },
            // Sizing commands (mild local scaling)
            "tiny" | "scriptsize" => Node::Scale { factor: 0.72, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Space(0.0))) },
            "small" | "footnotesize" => Node::Scale { factor: 0.86, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Space(0.0))) },
            "large" | "Large" => Node::Scale { factor: 1.18, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Space(0.0))) },
            "LARGE" | "huge" | "Huge" => Node::Scale { factor: 1.35, body: Box::new(self.parse_arg().unwrap_or_else(|| Node::Space(0.0))) },
            // Ignore formatting/label directives cleanly
            "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle" | "nonumber" | "notag" | "allowbreak" | "mathstrut" => Node::Space(0.0),
            "label" | "ref" | "eqref" => {
                let id = self.parse_raw_braced();
                if cmd == "eqref" {
                    Node::Text(format!("({id})"))
                } else if cmd == "ref" {
                    Node::Text(id)
                } else {
                    Node::Space(0.0)
                }
            }
            "pmod" => {
                let arg = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Seq(vec![
                    Node::Space(0.45),
                    Node::Symbol { text: "(".into(), style: Style::Math, kind: AtomKind::Open, scale: 1.0 },
                    Node::Symbol { text: "mod".into(), style: Style::Math, kind: AtomKind::Func, scale: 1.0 },
                    arg,
                    Node::Symbol { text: ")".into(), style: Style::Math, kind: AtomKind::Close, scale: 1.0 },
                ])
            }
            "pod" => {
                let arg = self.parse_arg().unwrap_or_else(|| Node::Seq(Vec::new()));
                Node::Seq(vec![
                    Node::Space(0.35),
                    Node::Delim { left: "(".into(), right: ")".into(), body: Box::new(arg) },
                ])
            }
            // Explicit spacing
            "," | "thinspace" => Node::Space(0.17),
            ":" | ">" | "medspace" => Node::Space(0.22),
            ";" | "thickspace" => Node::Space(0.28),
            " " | "enspace" => Node::Space(0.35),
            "!" | "negthinspace" => Node::Space(-0.14),
            "quad" => Node::Space(1.0),
            "qquad" => Node::Space(2.0),
            "hspace" | "kern" | "mkern" => {
                let _ = self.parse_raw_braced();
                Node::Space(0.5)
            }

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
            | "sinh" | "cosh" | "tanh" | "coth" | "sech" | "csch" | "log" | "ln" | "lg" | "exp"
            | "gcd" | "lcm" | "dim" | "ker" | "deg" | "hom" | "mod" | "bmod" | "Tr" | "tr"
            | "rank" | "span" | "Var" | "Cov" | "erf" | "erfc" | "Res" | "pv" | "sgn" | "sign"
            | "diag" | "proj" | "supp" | "im" | "coker" | "End" | "Aut" | "Hom" | "Ext" | "Tor" => {
                let txt = if cmd == "bmod" { "mod" } else { cmd };
                Node::Symbol { text: txt.into(), style: Style::Math, kind: AtomKind::Func, scale: 1.0 }
            }
            // Big operators
            "sum" => Node::Symbol { text: "∑".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.48 },
            "prod" => Node::Symbol { text: "∏".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.48 },
            "coprod" => Node::Symbol { text: "∐".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.48 },
            "int" | "intop" => Node::Symbol { text: "∫".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "iint" => Node::Symbol { text: "∬".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "iiint" => Node::Symbol { text: "∭".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "iiiint" => Node::Symbol { text: "⨌".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "oint" => Node::Symbol { text: "∮".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "oiint" => Node::Symbol { text: "∯".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.55 },
            "bigcup" => Node::Symbol { text: "⋃".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigcap" => Node::Symbol { text: "⋂".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigsqcup" => Node::Symbol { text: "⨆".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "biguplus" => Node::Symbol { text: "⨄".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigoplus" => Node::Symbol { text: "⨁".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigotimes" => Node::Symbol { text: "⨂".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigodot" => Node::Symbol { text: "⨀".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigvee" => Node::Symbol { text: "⋁".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            "bigwedge" => Node::Symbol { text: "⋀".into(), style: Style::Math, kind: AtomKind::Op, scale: 1.42 },
            // Standard symbol table (~450+ AMS / stmaryrd symbols)
            _ => {
                if let Some((sym, kind, italic)) = lookup_symbol(cmd) {
                    Node::Symbol {
                        text: sym.into(),
                        style: if italic { Style::MathItalic } else { Style::Math },
                        kind,
                        scale: 1.0,
                    }
                } else {
                    Node::Symbol { text: format!("\\{cmd}"), style: Style::Mono, kind: AtomKind::Ord, scale: 0.85 }
                }
            }
        }
    }

    fn parse_sub_toks(&mut self, toks: Vec<Tok>) -> Node {
        let mut sub = Parser {
            toks,
            pos: 0,
            depth: self.depth + 1,
            macro_expansions: self.macro_expansions,
            macros: self.macros,
            tag: None,
        };
        sub.parse_seq(Stop::Eof)
    }

    #[allow(clippy::too_many_arguments)]
    fn parse_matrix_from_toks(
        &mut self,
        toks: Vec<Tok>,
        left: &str,
        right: &str,
        cols: Vec<ColAlign>,
        vbars: Vec<usize>,
        small: bool,
        tight: bool,
        aligned_pairs: bool,
    ) -> Node {
        let mut sub = Parser {
            toks,
            pos: 0,
            depth: self.depth + 1,
            macro_expansions: self.macro_expansions,
            macros: self.macros,
            tag: None,
        };
        let mut rows = Vec::new();
        let mut cur = Vec::new();
        while sub.peek().is_some() {
            cur.push(sub.parse_seq(Stop::Cell));
            match sub.peek() {
                Some(Tok::Amp) => {
                    sub.next();
                }
                Some(Tok::Newline) => {
                    sub.next();
                    rows.push(std::mem::take(&mut cur));
                }
                _ => break,
            }
        }
        if !cur.is_empty() {
            rows.push(cur);
        }
        Node::Matrix {
            rows,
            left: left.into(),
            right: right.into(),
            cols,
            vbars,
            hlines: Vec::new(),
            small,
            tight,
            aligned_pairs,
        }
    }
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

// ---------------------------------------------------------------------------
// mhchem (`\ce{...}`) Native Chemistry Parser
// ---------------------------------------------------------------------------

fn parse_mhchem(src: &str) -> Node {
    let mut items: Vec<Node> = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut i = 0;

    while i < n {
        // Reaction arrows: ->, <-, <=>, <->, ->[above][below]
        if i + 2 < n && chars[i] == '<' && (chars[i + 1] == '=' || chars[i + 1] == '-') && chars[i + 2] == '>' {
            let kind = if chars[i + 1] == '=' { ArrowKind::Equilibrium } else { ArrowKind::LeftRight };
            i += 3;
            let (above, below) = parse_ce_arrow_labels(&chars, &mut i);
            items.push(Node::ExtArrow { kind, above, below });
            continue;
        }
        if i + 1 < n && ((chars[i] == '-' && chars[i + 1] == '>') || (chars[i] == '<' && chars[i + 1] == '-')) {
            let kind = if chars[i] == '-' { ArrowKind::Right } else { ArrowKind::Left };
            i += 2;
            let (above, below) = parse_ce_arrow_labels(&chars, &mut i);
            items.push(Node::ExtArrow { kind, above, below });
            continue;
        }
        let c = chars[i];
        if c.is_whitespace() {
            while i < n && chars[i].is_whitespace() {
                i += 1;
            }
            items.push(Node::Space(0.22));
            continue;
        }
        // Plus between reactants/products vs charge sign on an ion (`H+`, `OH-`, `Fe^2+`)
        if c == '+' || c == '-' {
            let prev_space = i == 0 || chars[i - 1].is_whitespace();
            let next_space = i + 1 >= n || chars[i + 1].is_whitespace();
            if prev_space && next_space {
                items.push(Node::Symbol {
                    text: if c == '+' { "+".into() } else { "−".into() },
                    style: Style::Math,
                    kind: AtomKind::Bin,
                    scale: 1.0,
                });
                i += 1;
                continue;
            }
            // Trailing ion charge `H+`, `Cl-`, `e-`
            if !prev_space && (next_space || matches!(chars.get(i + 1), Some(')' | ',' | ';'))) {
                let sign = if c == '+' { "+" } else { "−" };
                let charge = Node::Symbol { text: sign.into(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 };
                if let Some(prev) = items.pop() {
                    items.push(Node::Script { base: Box::new(prev), sub: None, sup: Some(Box::new(charge)), limits: false });
                } else {
                    items.push(charge);
                }
                i += 1;
                continue;
            }
        }
        // Explicit superscript charge `Fe^2+`, `SO4^2-`, `^{3+}`
        if c == '^' {
            i += 1;
            let mut sup_str = String::new();
            if i < n && chars[i] == '{' {
                i += 1;
                while i < n && chars[i] != '}' {
                    sup_str.push(chars[i]);
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
            } else {
                while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '+' || chars[i] == '-') {
                    sup_str.push(chars[i]);
                    i += 1;
                }
            }
            let sup_node = Node::Symbol { text: sup_str.replace('-', "−"), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 };
            if let Some(prev) = items.pop() {
                match prev {
                    Node::Script { base, sub, sup: None, limits } => {
                        items.push(Node::Script { base, sub, sup: Some(Box::new(sup_node)), limits });
                    }
                    other => {
                        items.push(Node::Script { base: Box::new(other), sub: None, sup: Some(Box::new(sup_node)), limits: false });
                    }
                }
            }
            continue;
        }
        // Hydrate dot (`*` or `.` between formulas)
        if c == '*' || (c == '.' && i > 0 && !chars[i - 1].is_ascii_digit()) {
            items.push(Node::Symbol { text: "·".into(), style: Style::Math, kind: AtomKind::Bin, scale: 1.0 });
            i += 1;
            continue;
        }
        // Digits: stoichiometric coefficient at start/after space, otherwise automatic chemical subscript (`H2O`, `(OH)2`)
        if c.is_ascii_digit() {
            let start = i;
            let is_coeff = i == 0 || chars[i - 1].is_whitespace() || chars[i - 1] == '*' || chars[i - 1] == '+';
            while i < n && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            let num: String = chars[start..i].iter().collect();
            let node = Node::Symbol { text: num, style: Style::Math, kind: AtomKind::Ord, scale: 1.0 };
            if is_coeff {
                items.push(node);
            } else if let Some(prev) = items.pop() {
                items.push(Node::Script { base: Box::new(prev), sub: Some(Box::new(node)), sup: None, limits: false });
            } else {
                items.push(node);
            }
            continue;
        }
        // Upright element symbols & parentheses/states
        if c.is_ascii_alphabetic() {
            let start = i;
            i += 1;
            while i < n && chars[i].is_ascii_lowercase() {
                i += 1;
            }
            let sym: String = chars[start..i].iter().collect();
            items.push(Node::Symbol { text: sym, style: Style::Math, kind: AtomKind::Ord, scale: 1.0 });
            continue;
        }
        items.push(Node::Symbol { text: c.to_string(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 });
        i += 1;
    }
    Node::Seq(items)
}

fn parse_ce_arrow_labels(chars: &[char], i: &mut usize) -> (Option<Box<Node>>, Option<Box<Node>>) {
    let read_br = |idx: &mut usize| -> Option<Box<Node>> {
        if *idx < chars.len() && chars[*idx] == '[' {
            *idx += 1;
            let start = *idx;
            let mut depth = 1usize;
            while *idx < chars.len() {
                if chars[*idx] == '[' {
                    depth += 1;
                } else if chars[*idx] == ']' {
                    depth -= 1;
                    if depth == 0 {
                        let s: String = chars[start..*idx].iter().collect();
                        *idx += 1;
                        return Some(Box::new(Node::Text(s)));
                    }
                }
                *idx += 1;
            }
        }
        None
    };
    let above = read_br(i);
    let below = read_br(i);
    (above, below)
}

// ---------------------------------------------------------------------------
// siunitx (`\SI`, `\si`, `\unit`, `\num`) Helpers
// ---------------------------------------------------------------------------

fn format_si_num(raw: &str) -> Node {
    let s = raw.trim();
    if let Some((mant, exp)) = s.split_once('e').or_else(|| s.split_once('E')) {
        let mut out = Vec::new();
        if !mant.is_empty() {
            out.push(Node::Symbol { text: mant.replace('-', "−"), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 });
            out.push(Node::Symbol { text: "×".into(), style: Style::Math, kind: AtomKind::Bin, scale: 1.0 });
        }
        let base = Node::Symbol { text: "10".into(), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 };
        let sup = Node::Symbol { text: exp.trim_start_matches('+').replace('-', "−"), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 };
        out.push(Node::Script { base: Box::new(base), sub: None, sup: Some(Box::new(sup)), limits: false });
        Node::Seq(out)
    } else {
        Node::Symbol { text: s.replace('-', "−"), style: Style::Math, kind: AtomKind::Ord, scale: 1.0 }
    }
}

fn format_si_unit(raw: &str) -> Node {
    let toks = tokenize(raw);
    let mut out = String::new();
    for t in toks {
        match t {
            Tok::Cmd(c) => {
                if let Some(u) = si_unit_macro(&c) {
                    out.push_str(u);
                } else if let Some((sym, _, _)) = lookup_symbol(&c) {
                    out.push_str(sym);
                } else {
                    out.push_str(&c);
                }
            }
            Tok::Char('.') => out.push('·'),
            Tok::Char(c) => out.push(c),
            Tok::Space => out.push(' '),
            _ => {}
        }
    }
    Node::Symbol { text: out, style: Style::Math, kind: AtomKind::Ord, scale: 1.0 }
}

fn format_si_qty(val: &str, unit: &str) -> Node {
    Node::Seq(vec![format_si_num(val), Node::Space(0.20), format_si_unit(unit)])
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
                    'a'..='z' => char::from_u32(0x1D552 + (c as u32 - 'a' as u32)).unwrap_or(c),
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
    Text { x: f32, y: f32, size: f32, style: Style, text: String, color: Option<Rgb> },
    Rule { x: f32, y: f32, w: f32, h: f32, color: Option<Rgb> },
    FillRect { x: f32, y: f32, w: f32, h: f32, radius: f32, color: Rgb, alpha: f32 },
    Poly { pts: Vec<(f32, f32)>, width: f32, color: Option<Rgb> },
}

#[derive(Clone, Debug)]
pub struct MathBox {
    pub w: f32,
    pub ascent: f32,
    pub descent: f32,
    pub ops: Vec<MathOp>,
    /// Optional right-aligned equation tag from `\tag{...}`.
    pub tag: Option<String>,
}

impl MathBox {
    fn empty() -> Self {
        MathBox { w: 0.0, ascent: 0.0, descent: 0.0, ops: Vec::new(), tag: None }
    }

    fn shift(&mut self, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        for op in &mut self.ops {
            match op {
                MathOp::Text { x, y, .. } | MathOp::Rule { x, y, .. } | MathOp::FillRect { x, y, .. } => {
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
                MathOp::Rule { x, y, w, h, .. } => {
                    *x *= factor;
                    *y *= factor;
                    *w *= factor;
                    *h = (*h * factor).max(0.8);
                }
                MathOp::FillRect { x, y, w, h, radius, .. } => {
                    *x *= factor;
                    *y *= factor;
                    *w *= factor;
                    *h *= factor;
                    *radius *= factor;
                }
                MathOp::Poly { pts, width, .. } => {
                    for (px, py) in pts {
                        *px *= factor;
                        *py *= factor;
                    }
                    *width = (*width * factor).max(0.8);
                }
            }
        }
    }

    pub fn draw(&self, p: &mut Painter, ox: f32, baseline_y: f32, default_color: Rgb) {
        for op in &self.ops {
            match op {
                MathOp::FillRect { x, y, w, h, radius, color, alpha } => {
                    p.rect(Area::new(ox + *x, baseline_y + *y, *w, *h), *radius, *color, *alpha);
                }
                MathOp::Text { x, y, size, style, text, color } => {
                    p.text_styled(*style, text, ox + *x, baseline_y + *y, *size, color.unwrap_or(default_color));
                }
                MathOp::Rule { x, y, w, h, color } => {
                    p.rect(Area::new(ox + *x, baseline_y + *y, *w, *h), 0.0, color.unwrap_or(default_color), 0.92);
                }
                MathOp::Poly { pts, width, color } => {
                    let shifted: Vec<(f32, f32)> = pts.iter().map(|&(px, py)| (ox + px, baseline_y + py)).collect();
                    p.polyline(&shifted, *width, color.unwrap_or(default_color), 0.94);
                }
            }
        }
    }
}

/// Parse and lay out a LaTeX math string using a shared document `MacroEnv`.
pub fn layout_math_with_macros(src: &str, fonts: &Fonts, size: f32, display: bool, macros: &mut MacroEnv) -> MathBox {
    let mut parser = Parser::new(src, macros);
    let ast = parser.parse_seq(Stop::Eof);
    let tag = parser.tag.take();
    let mut ctx = Ctx { fonts, display, variant: FontVariant::Normal, color: None };
    let mut b = ctx.layout(&ast, size);
    b.tag = tag;
    b
}

#[cfg(test)]
pub fn layout_math(src: &str, fonts: &Fonts, size: f32, display: bool) -> MathBox {
    let mut env = MacroEnv::default();
    layout_math_with_macros(src, fonts, size, display, &mut env)
}

struct Ctx<'a> {
    fonts: &'a Fonts,
    display: bool,
    variant: FontVariant,
    color: Option<Rgb>,
}

impl Ctx<'_> {
    fn layout(&mut self, node: &Node, size: f32) -> MathBox {
        match node {
            Node::Seq(items) => self.layout_seq(items, size),
            Node::Space(em) => MathBox { w: (*em * size).max(0.0), ascent: 0.0, descent: 0.0, ops: Vec::new(), tag: None },
            Node::Text(s) => {
                let w = self.fonts.width_styled(Style::Regular, s, size * 0.92);
                MathBox {
                    w,
                    ascent: size * 0.72,
                    descent: size * 0.20,
                    ops: vec![MathOp::Text { x: 0.0, y: 0.0, size: size * 0.92, style: Style::Regular, text: s.clone(), color: self.color }],
                    tag: None,
                }
            }
            Node::Symbol { text, style, kind, scale } => {
                let (mapped, st) = map_font_variant(self.variant, text, *style);
                let eff_scale = if *kind == AtomKind::Op && !self.display && *scale > 1.1 { 1.15 } else { *scale };
                let sz = size * eff_scale;
                let w = self.fonts.width_styled(st, &mapped, sz);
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
                    ops: vec![MathOp::Text { x: 0.0, y: y_off, size: sz, style: st, text: mapped, color: self.color }],
                    tag: None,
                }
            }
            Node::Styled { variant, body } => {
                let prev = self.variant;
                self.variant = *variant;
                let b = self.layout(body, size);
                self.variant = prev;
                b
            }
            Node::Color { color, body } => {
                let prev = self.color;
                self.color = Some(*color);
                let b = self.layout(body, size);
                self.color = prev;
                b
            }
            Node::Scale { factor, body } => self.layout(body, (size * *factor).clamp(6.0, 64.0)),
            Node::Script { base, sub, sup, limits } => self.layout_script(base, sub.as_deref(), sup.as_deref(), *limits, size),
            Node::Prescript { pre_sub, pre_sup, base } => self.layout_prescript(pre_sub.as_deref(), pre_sup.as_deref(), base, size),
            Node::Frac { num, den, bar, bar_scale, display_override } => self.layout_frac(num, den, *bar, *bar_scale, *display_override, size),
            Node::Sqrt { index, body } => self.layout_sqrt(index.as_deref(), body, size),
            Node::Delim { left, right, body } => {
                let inner = self.layout(body, size);
                self.wrap_delims(inner, left, right, size)
            }
            Node::Accent { kind, body } => self.layout_accent(*kind, body, size),
            Node::Brace { kind, body, label } => self.layout_brace(*kind, body, label.as_deref(), size),
            Node::OverUnder { over, under, body } => self.layout_over_under(over.as_deref(), under.as_deref(), body, size),
            Node::ExtArrow { kind, above, below } => self.layout_ext_arrow(*kind, above.as_deref(), below.as_deref(), size),
            Node::Boxed { body, border, fill } => self.layout_boxed(body, *border, *fill, size),
            Node::Cancel { kind, body, to } => self.layout_cancel(*kind, body, to.as_deref(), size),
            Node::Phantom { kind, body } => {
                let b = self.layout(body, size);
                match kind {
                    PhantomKind::Both => MathBox { w: b.w, ascent: b.ascent, descent: b.descent, ops: Vec::new(), tag: None },
                    PhantomKind::Horiz => MathBox { w: b.w, ascent: 0.0, descent: 0.0, ops: Vec::new(), tag: None },
                    PhantomKind::Vert => MathBox { w: 0.0, ascent: b.ascent, descent: b.descent, ops: Vec::new(), tag: None },
                }
            }
            Node::Smash(body) => {
                let mut b = self.layout(body, size);
                b.ascent = 0.0;
                b.descent = 0.0;
                b
            }
            Node::Lap { kind, body } => {
                let mut b = self.layout(body, size);
                match kind {
                    LapKind::Right => {}
                    LapKind::Left => b.shift(-b.w, 0.0),
                    LapKind::Center => b.shift(-b.w * 0.5, 0.0),
                }
                b.w = 0.0;
                b
            }
            Node::Not(body) => {
                let mut b = self.layout(body, size);
                let stroke = (size * 0.062).max(1.0);
                b.ops.push(MathOp::Poly {
                    pts: vec![(b.w * 0.15, b.descent * 0.8), (b.w * 0.85, -b.ascent * 0.9)],
                    width: stroke,
                    color: self.color,
                });
                b
            }
            Node::Matrix { rows, left, right, cols, vbars, hlines, small, tight, aligned_pairs } => {
                self.layout_matrix(rows, left, right, cols, vbars, hlines, *small, *tight, *aligned_pairs, size)
            }
        }
    }

    fn atom_kind(node: &Node) -> AtomKind {
        match node {
            Node::Symbol { kind, .. } => *kind,
            Node::Script { base, .. } => Self::atom_kind(base),
            Node::ExtArrow { .. } => AtomKind::Rel,
            Node::Color { body, .. } | Node::Styled { body, .. } | Node::Not(body) => Self::atom_kind(body),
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
            if k == AtomKind::Bin && matches!(prev_kind, None | Some(AtomKind::Open | AtomKind::Rel | AtomKind::Bin | AtomKind::Punct | AtomKind::Op)) {
                k = AtomKind::Ord;
            }
            let gap = if idx == 0 {
                0.0
            } else {
                match (prev_kind, k) {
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
        MathBox { w: x, ascent, descent, ops, tag: None }
    }

    fn layout_script(&mut self, base: &Node, sub: Option<&Node>, sup: Option<&Node>, limits: bool, size: f32) -> MathBox {
        let mut base_box = self.layout(base, size);
        let sc_sz = (size * 0.68).max(7.5);
        let prev_disp = self.display;
        self.display = false;
        let sub_box = sub.map(|n| self.layout(n, sc_sz));
        let sup_box = sup.map(|n| self.layout(n, sc_sz));
        self.display = prev_disp;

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
                let gap = size * 0.15;
                let y = -(base_box.ascent + gap + sb.descent);
                sb.shift((max_w - sb.w) * 0.5, y);
                ascent = ascent.max(-y + sb.ascent);
                ops.extend(sb.ops);
            }
            if let Some(mut sb) = sub_box {
                let gap = size * 0.15;
                let y = base_box.descent + gap + sb.ascent;
                sb.shift((max_w - sb.w) * 0.5, y);
                descent = descent.max(y + sb.descent);
                ops.extend(sb.ops);
            }
            return MathBox { w: max_w, ascent, descent, ops, tag: None };
        }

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
        MathBox { w: x_sc + extra_w, ascent, descent, ops, tag: None }
    }

    fn layout_prescript(&mut self, pre_sub: Option<&Node>, pre_sup: Option<&Node>, base: &Node, size: f32) -> MathBox {
        let mut bb = self.layout(base, size);
        let sc_sz = (size * 0.68).max(7.5);
        let prev = self.display;
        self.display = false;
        let sub_b = pre_sub.map(|n| self.layout(n, sc_sz));
        let sup_b = pre_sup.map(|n| self.layout(n, sc_sz));
        self.display = prev;

        let pre_w = sub_b.as_ref().map_or(0.0, |b| b.w).max(sup_b.as_ref().map_or(0.0, |b| b.w));
        let mut ops = Vec::new();
        let mut ascent = bb.ascent;
        let mut descent = bb.descent;

        if let Some(mut sb) = sup_b {
            let sy = -((bb.ascent * 0.58).max(size * 0.42));
            sb.shift(pre_w - sb.w, sy);
            ascent = ascent.max(-sy + sb.ascent);
            ops.extend(sb.ops);
        }
        if let Some(mut sb) = sub_b {
            let sy = (bb.descent * 0.65).max(size * 0.24);
            sb.shift(pre_w - sb.w, sy);
            descent = descent.max(sy + sb.descent);
            ops.extend(sb.ops);
        }
        let gap = if pre_w > 0.0 { size * 0.05 } else { 0.0 };
        bb.shift(pre_w + gap, 0.0);
        ops.extend(bb.ops);
        MathBox { w: pre_w + gap + bb.w, ascent, descent, ops, tag: None }
    }

    fn layout_frac(&mut self, num: &Node, den: &Node, bar: bool, bar_scale: f32, disp_ov: Option<bool>, size: f32) -> MathBox {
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
        let bar_h = (size * 0.058 * bar_scale).max(0.95);
        let gap = size * if is_disp { 0.19 } else { 0.13 };

        let num_y = axis - bar_h * 0.5 - gap - nb.descent;
        let den_y = axis + bar_h * 0.5 + gap + db.ascent;

        nb.shift((bar_w - nb.w) * 0.5, num_y);
        db.shift((bar_w - db.w) * 0.5, den_y);

        let mut ops = Vec::new();
        ops.extend(nb.ops);
        if bar {
            ops.push(MathOp::Rule { x: 0.0, y: axis - bar_h * 0.5, w: bar_w, h: bar_h, color: self.color });
        }
        ops.extend(db.ops);

        let ascent = (-num_y + nb.ascent).max(size * 0.70);
        let descent = (den_y + db.descent).max(size * 0.22);
        let side = size * 0.08;
        let mut out = MathBox { w: bar_w + side * 2.0, ascent, descent, ops, tag: None };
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
            ib.shift(0.0, iy);
            ascent = ascent.max(-iy + ib.ascent);
            ops.extend(ib.ops);
        }

        let x0 = left_extra;
        let x_body = x0 + hook_w + size * 0.08;
        let x_end = x_body + inner.w + size * 0.08;
        let mid_y = top_y + h * 0.58;

        ops.push(MathOp::Poly {
            pts: vec![
                (x0, mid_y),
                (x0 + hook_w * 0.22, mid_y - size * 0.08),
                (x0 + hook_w * 0.52, bot_y - stroke * 0.5),
                (x0 + hook_w, top_y + stroke * 0.5),
                (x_end, top_y + stroke * 0.5),
            ],
            width: stroke,
            color: self.color,
        });

        inner.shift(x_body, 0.0);
        ops.extend(inner.ops);
        MathBox { w: x_end + size * 0.05, ascent, descent: bot_y, ops, tag: None }
    }

    fn layout_brace(&mut self, kind: BraceKind, body: &Node, label: Option<&Node>, size: f32) -> MathBox {
        let mut bb = self.layout(body, size);
        let prev = self.display;
        self.display = false;
        let lb = label.map(|n| self.layout(n, (size * 0.68).max(7.5)));
        self.display = prev;

        let max_w = bb.w.max(lb.as_ref().map_or(0.0, |x| x.w));
        let bx0 = (max_w - bb.w) * 0.5;
        let bw = bb.w.max(size * 0.8);
        let stroke = (size * 0.060).max(1.0);
        let brace_h = size * 0.28;
        let r = (brace_h * 0.48).min(bw * 0.14);
        let mut ops = Vec::new();
        let mut ascent = bb.ascent;
        let mut descent = bb.descent;

        bb.shift(bx0, 0.0);
        ops.extend(bb.ops);

        let mid_x = bx0 + bw * 0.5;
        match kind {
            BraceKind::Over => {
                let y_bot = -(bb.ascent + size * 0.14);
                let y_mid = y_bot - brace_h * 0.5;
                let y_tip = y_bot - brace_h;
                ops.push(MathOp::Poly {
                    pts: vec![
                        (bx0, y_bot),
                        (bx0 + r * 0.4, y_mid + r * 0.2),
                        (bx0 + r, y_mid),
                        (mid_x - r, y_mid),
                        (mid_x - r * 0.3, y_mid - r * 0.25),
                        (mid_x, y_tip),
                        (mid_x + r * 0.3, y_mid - r * 0.25),
                        (mid_x + r, y_mid),
                        (bx0 + bw - r, y_mid),
                        (bx0 + bw - r * 0.4, y_mid + r * 0.2),
                        (bx0 + bw, y_bot),
                    ],
                    width: stroke,
                    color: self.color,
                });
                ascent = (-y_tip + size * 0.08).max(ascent);
                if let Some(mut l) = lb {
                    let ly = y_tip - size * 0.14 - l.descent;
                    l.shift((max_w - l.w) * 0.5, ly);
                    ascent = (-ly + l.ascent).max(ascent);
                    ops.extend(l.ops);
                }
            }
            BraceKind::Under => {
                let y_top = bb.descent + size * 0.14;
                let y_mid = y_top + brace_h * 0.5;
                let y_tip = y_top + brace_h;
                ops.push(MathOp::Poly {
                    pts: vec![
                        (bx0, y_top),
                        (bx0 + r * 0.4, y_mid - r * 0.2),
                        (bx0 + r, y_mid),
                        (mid_x - r, y_mid),
                        (mid_x - r * 0.3, y_mid + r * 0.25),
                        (mid_x, y_tip),
                        (mid_x + r * 0.3, y_mid + r * 0.25),
                        (mid_x + r, y_mid),
                        (bx0 + bw - r, y_mid),
                        (bx0 + bw - r * 0.4, y_mid - r * 0.2),
                        (bx0 + bw, y_top),
                    ],
                    width: stroke,
                    color: self.color,
                });
                descent = (y_tip + size * 0.08).max(descent);
                if let Some(mut l) = lb {
                    let ly = y_tip + size * 0.14 + l.ascent;
                    l.shift((max_w - l.w) * 0.5, ly);
                    descent = (ly + l.descent).max(descent);
                    ops.extend(l.ops);
                }
            }
        }
        MathBox { w: max_w, ascent, descent, ops, tag: None }
    }

    fn layout_ext_arrow(&mut self, kind: ArrowKind, above: Option<&Node>, below: Option<&Node>, size: f32) -> MathBox {
        let sc_sz = (size * 0.68).max(7.5);
        let prev = self.display;
        self.display = false;
        let ab = above.map(|n| self.layout(n, sc_sz));
        let bb = below.map(|n| self.layout(n, sc_sz));
        self.display = prev;

        let lbl_w = ab.as_ref().map_or(0.0, |b| b.w).max(bb.as_ref().map_or(0.0, |b| b.w));
        let w = (lbl_w + size * 0.85).max(size * 1.45);
        let axis = -0.28 * size;
        let stroke = (size * 0.062).max(1.0);
        let head = size * 0.24;
        let mut ops = Vec::new();
        let mut ascent = size * 0.65;
        let mut descent = size * 0.18;

        let double = matches!(kind, ArrowKind::DoubleRight | ArrowKind::DoubleLeft | ArrowKind::DoubleLeftRight | ArrowKind::Equal);
        if kind == ArrowKind::Equilibrium {
            let dy = size * 0.10;
            ops.push(MathOp::Poly { pts: vec![(0.0, axis - dy), (w, axis - dy), (w - head, axis - dy - head * 0.65)], width: stroke, color: self.color });
            ops.push(MathOp::Poly { pts: vec![(w, axis + dy), (0.0, axis + dy), (head, axis + dy + head * 0.65)], width: stroke, color: self.color });
        } else if double {
            let dy = size * 0.09;
            let x0 = if matches!(kind, ArrowKind::DoubleLeft | ArrowKind::DoubleLeftRight) { head * 0.55 } else { 0.0 };
            let x1 = if matches!(kind, ArrowKind::DoubleRight | ArrowKind::DoubleLeftRight) { w - head * 0.55 } else { w };
            ops.push(MathOp::Rule { x: x0, y: axis - dy - stroke * 0.5, w: (x1 - x0).max(2.0), h: stroke, color: self.color });
            ops.push(MathOp::Rule { x: x0, y: axis + dy - stroke * 0.5, w: (x1 - x0).max(2.0), h: stroke, color: self.color });
            if matches!(kind, ArrowKind::DoubleRight | ArrowKind::DoubleLeftRight) {
                ops.push(MathOp::Poly {
                    pts: vec![(w - head * 1.15, axis - head * 0.9), (w, axis), (w - head * 1.15, axis + head * 0.9)],
                    width: stroke,
                    color: self.color,
                });
            }
            if matches!(kind, ArrowKind::DoubleLeft | ArrowKind::DoubleLeftRight) {
                ops.push(MathOp::Poly {
                    pts: vec![(head * 1.15, axis - head * 0.9), (0.0, axis), (head * 1.15, axis + head * 0.9)],
                    width: stroke,
                    color: self.color,
                });
            }
        } else {
            ops.push(MathOp::Rule { x: 0.0, y: axis - stroke * 0.5, w, h: stroke, color: self.color });
            if matches!(kind, ArrowKind::Right | ArrowKind::LeftRight | ArrowKind::HookRight | ArrowKind::MapsTo) {
                ops.push(MathOp::Poly {
                    pts: vec![(w - head, axis - head * 0.72), (w, axis), (w - head, axis + head * 0.72)],
                    width: stroke,
                    color: self.color,
                });
            }
            if matches!(kind, ArrowKind::Left | ArrowKind::LeftRight | ArrowKind::HookLeft) {
                ops.push(MathOp::Poly {
                    pts: vec![(head, axis - head * 0.72), (0.0, axis), (head, axis + head * 0.72)],
                    width: stroke,
                    color: self.color,
                });
            }
            if kind == ArrowKind::MapsTo {
                ops.push(MathOp::Rule { x: 0.0, y: axis - head * 0.85, w: stroke, h: head * 1.7, color: self.color });
            }
            if kind == ArrowKind::HookRight {
                let r = size * 0.11;
                ops.push(MathOp::Poly { pts: vec![(r, axis - r * 2.0), (0.0, axis - r), (r, axis)], width: stroke, color: self.color });
            }
            if kind == ArrowKind::HookLeft {
                let r = size * 0.11;
                ops.push(MathOp::Poly { pts: vec![(w - r, axis - r * 2.0), (w, axis - r), (w - r, axis)], width: stroke, color: self.color });
            }
        }

        if let Some(mut a) = ab {
            let ay = axis - size * 0.24 - a.descent;
            a.shift((w - a.w) * 0.5, ay);
            ascent = ascent.max(-ay + a.ascent);
            ops.extend(a.ops);
        }
        if let Some(mut b) = bb {
            let by = axis + size * 0.26 + b.ascent;
            b.shift((w - b.w) * 0.5, by);
            descent = descent.max(by + b.descent);
            ops.extend(b.ops);
        }
        MathBox { w, ascent, descent, ops, tag: None }
    }

    fn layout_boxed(&mut self, body: &Node, border: Option<Rgb>, fill: Option<Rgb>, size: f32) -> MathBox {
        let mut inner = self.layout(body, size);
        let pad_x = size * 0.28;
        let pad_y = size * 0.20;
        let stroke = (size * 0.062).max(1.0);
        let w = inner.w + pad_x * 2.0;
        let top = -(inner.ascent + pad_y);
        let bot = inner.descent + pad_y;
        let h = bot - top;
        let mut ops = Vec::new();
        if let Some(bg) = fill {
            ops.push(MathOp::FillRect { x: 0.0, y: top, w, h, radius: 3.0, color: bg, alpha: 0.24 });
        }
        if fill.is_none() || border.is_some() {
            let bcol = border.or(self.color);
            ops.push(MathOp::Poly {
                pts: vec![(0.0, top), (w, top), (w, bot), (0.0, bot), (0.0, top)],
                width: stroke,
                color: bcol,
            });
        }
        inner.shift(pad_x, 0.0);
        ops.extend(inner.ops);
        MathBox { w, ascent: -top + stroke, descent: bot + stroke, ops, tag: None }
    }

    fn layout_cancel(&mut self, kind: CancelKind, body: &Node, to: Option<&Node>, size: f32) -> MathBox {
        let inner = self.layout(body, size);
        let stroke = (size * 0.065).max(1.1);
        let top = -inner.ascent - size * 0.05;
        let bot = inner.descent + size * 0.05;
        let mut ops = inner.ops;
        let mut w = inner.w;
        let mut ascent = inner.ascent;
        let slash_col = self.color.or(Some([0xf0, 0x7a, 0x6a]));

        if matches!(kind, CancelKind::Forward | CancelKind::Cross) {
            ops.push(MathOp::Poly { pts: vec![(0.0, bot), (inner.w, top)], width: stroke, color: slash_col });
            if to.is_some() {
                let ah = size * 0.22;
                ops.push(MathOp::Poly {
                    pts: vec![(inner.w - ah, top), (inner.w, top), (inner.w, top + ah)],
                    width: stroke,
                    color: slash_col,
                });
            }
        }
        if matches!(kind, CancelKind::Backward | CancelKind::Cross) {
            ops.push(MathOp::Poly { pts: vec![(0.0, top), (inner.w, bot)], width: stroke, color: slash_col });
        }
        if let Some(to_node) = to {
            let prev = self.display;
            self.display = false;
            let mut tb = self.layout(to_node, (size * 0.65).max(7.5));
            self.display = prev;
            let ty = top - size * 0.05 - tb.descent;
            tb.shift(inner.w + size * 0.06, ty);
            w = inner.w + size * 0.06 + tb.w;
            ascent = ascent.max(-ty + tb.ascent);
            ops.extend(tb.ops);
        }
        MathBox { w, ascent, descent: bot, ops, tag: None }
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
                    MathOp::Text { x: tx, .. } | MathOp::Rule { x: tx, .. } | MathOp::FillRect { x: tx, .. } => *tx += x,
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
        MathBox { w: x, ascent: (-top).max(inner.ascent), descent: bot.max(inner.descent), ops, tag: None }
    }

    fn draw_delim(&self, sym: &str, top: f32, bot: f32, size: f32) -> (f32, Vec<MathOp>) {
        let h = bot - top;
        let stroke = (size * 0.065).max(1.05);
        if h <= size * 1.45 && matches!(sym, "(" | ")" | "[" | "]" | "{" | "}" | "|" | "‖" | "⟨" | "⟩" | "⌊" | "⌋" | "⌈" | "⌉" | "⟦" | "⟧") {
            let w = self.fonts.width_styled(Style::Math, sym, size);
            return (w, vec![MathOp::Text { x: 0.0, y: 0.0, size, style: Style::Math, text: sym.into(), color: self.color }]);
        }
        let mid = (top + bot) * 0.5;
        let c = self.color;
        match sym {
            "(" => {
                let w = (size * 0.34).min(h * 0.22).max(size * 0.24);
                let pts = (0..=12)
                    .map(|i| {
                        let t = i as f32 / 12.0;
                        let s = 2.0 * t - 1.0;
                        (w * 0.2 + w * 0.78 * s * s, top + h * t)
                    })
                    .collect();
                (w, vec![MathOp::Poly { pts, width: stroke, color: c }])
            }
            ")" => {
                let w = (size * 0.34).min(h * 0.22).max(size * 0.24);
                let pts = (0..=12)
                    .map(|i| {
                        let t = i as f32 / 12.0;
                        let s = 2.0 * t - 1.0;
                        (w * 0.8 - w * 0.78 * s * s, top + h * t)
                    })
                    .collect();
                (w, vec![MathOp::Poly { pts, width: stroke, color: c }])
            }
            "[" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(w, top), (w * 0.2, top), (w * 0.2, bot), (w, bot)], width: stroke, color: c }])
            }
            "]" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(0.0, top), (w * 0.8, top), (w * 0.8, bot), (0.0, bot)], width: stroke, color: c }])
            }
            "⟦" => {
                let w = size * 0.44;
                (
                    w,
                    vec![
                        MathOp::Poly { pts: vec![(w, top), (w * 0.16, top), (w * 0.16, bot), (w, bot)], width: stroke, color: c },
                        MathOp::Rule { x: w * 0.44, y: top, w: stroke, h, color: c },
                    ],
                )
            }
            "⟧" => {
                let w = size * 0.44;
                (
                    w,
                    vec![
                        MathOp::Poly { pts: vec![(0.0, top), (w * 0.84, top), (w * 0.84, bot), (0.0, bot)], width: stroke, color: c },
                        MathOp::Rule { x: w * 0.56 - stroke, y: top, w: stroke, h, color: c },
                    ],
                )
            }
            "{" => {
                let w = size * 0.42;
                let r = (w * 0.42).min(h * 0.14);
                let pts = vec![
                    (w, top), (w * 0.56, top + r * 0.3), (w * 0.48, top + r), (w * 0.48, mid - r),
                    (w * 0.38, mid - r * 0.25), (w * 0.08, mid), (w * 0.38, mid + r * 0.25),
                    (w * 0.48, mid + r), (w * 0.48, bot - r), (w * 0.56, bot - r * 0.3), (w, bot),
                ];
                (w, vec![MathOp::Poly { pts, width: stroke, color: c }])
            }
            "}" => {
                let w = size * 0.42;
                let r = (w * 0.42).min(h * 0.14);
                let pts = vec![
                    (0.0, top), (w * 0.44, top + r * 0.3), (w * 0.52, top + r), (w * 0.52, mid - r),
                    (w * 0.62, mid - r * 0.25), (w * 0.92, mid), (w * 0.62, mid + r * 0.25),
                    (w * 0.52, mid + r), (w * 0.52, bot - r), (w * 0.44, bot - r * 0.3), (0.0, bot),
                ];
                (w, vec![MathOp::Poly { pts, width: stroke, color: c }])
            }
            "|" => {
                let w = size * 0.22;
                (w, vec![MathOp::Rule { x: w * 0.5 - stroke * 0.5, y: top, w: stroke, h, color: c }])
            }
            "‖" => {
                let w = size * 0.36;
                (
                    w,
                    vec![
                        MathOp::Rule { x: w * 0.28 - stroke * 0.5, y: top, w: stroke, h, color: c },
                        MathOp::Rule { x: w * 0.72 - stroke * 0.5, y: top, w: stroke, h, color: c },
                    ],
                )
            }
            "⟨" => {
                let w = size * 0.36;
                (w, vec![MathOp::Poly { pts: vec![(w * 0.9, top), (w * 0.12, mid), (w * 0.9, bot)], width: stroke, color: c }])
            }
            "⟩" => {
                let w = size * 0.36;
                (w, vec![MathOp::Poly { pts: vec![(w * 0.1, top), (w * 0.88, mid), (w * 0.1, bot)], width: stroke, color: c }])
            }
            "⌊" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(w * 0.2, top), (w * 0.2, bot), (w, bot)], width: stroke, color: c }])
            }
            "⌋" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(w * 0.8, top), (w * 0.8, bot), (0.0, bot)], width: stroke, color: c }])
            }
            "⌈" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(w, top), (w * 0.2, top), (w * 0.2, bot)], width: stroke, color: c }])
            }
            "⌉" => {
                let w = size * 0.30;
                (w, vec![MathOp::Poly { pts: vec![(0.0, top), (w * 0.8, top), (w * 0.8, bot)], width: stroke, color: c }])
            }
            _ => {
                let w = self.fonts.width_styled(Style::Math, sym, size);
                (w, vec![MathOp::Text { x: 0.0, y: 0.0, size, style: Style::Math, text: sym.into(), color: c }])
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
        let c = self.color;

        match kind {
            AccentKind::Bar | AccentKind::Overline => {
                ops.push(MathOp::Rule { x: 0.0, y: y_top, w, h: stroke, color: c });
                ascent = (-y_top + stroke + size * 0.05).max(ascent);
            }
            AccentKind::Underline => {
                let y_bot = b.descent + size * 0.10;
                ops.push(MathOp::Rule { x: 0.0, y: y_bot, w, h: stroke, color: c });
                descent = (y_bot + stroke + size * 0.04).max(descent);
            }
            AccentKind::Hat => {
                let tip = y_top - size * 0.15;
                ops.push(MathOp::Poly { pts: vec![(w * 0.12, y_top), (w * 0.50, tip), (w * 0.88, y_top)], width: stroke, color: c });
                ascent = (-tip + size * 0.06).max(ascent);
            }
            AccentKind::Check => {
                let dip = y_top;
                let hi = y_top - size * 0.15;
                ops.push(MathOp::Poly { pts: vec![(w * 0.14, hi), (w * 0.50, dip), (w * 0.86, hi)], width: stroke, color: c });
                ascent = (-hi + size * 0.06).max(ascent);
            }
            AccentKind::Breve => {
                let hi = y_top - size * 0.12;
                ops.push(MathOp::Poly { pts: vec![(w * 0.14, hi), (w * 0.32, y_top), (w * 0.68, y_top), (w * 0.86, hi)], width: stroke, color: c });
                ascent = (-hi + size * 0.06).max(ascent);
            }
            AccentKind::Acute => {
                let hi = y_top - size * 0.15;
                ops.push(MathOp::Poly { pts: vec![(w * 0.42, y_top), (w * 0.68, hi)], width: stroke, color: c });
                ascent = (-hi + size * 0.06).max(ascent);
            }
            AccentKind::Grave => {
                let hi = y_top - size * 0.15;
                ops.push(MathOp::Poly { pts: vec![(w * 0.58, y_top), (w * 0.32, hi)], width: stroke, color: c });
                ascent = (-hi + size * 0.06).max(ascent);
            }
            AccentKind::Vec | AccentKind::OverLeftArrow | AccentKind::OverLeftRightArrow => {
                let ay = y_top - size * 0.06;
                ops.push(MathOp::Poly { pts: vec![(w * 0.04, ay), (w * 0.96, ay)], width: stroke, color: c });
                if matches!(kind, AccentKind::Vec | AccentKind::OverLeftRightArrow) {
                    ops.push(MathOp::Poly {
                        pts: vec![(w * 0.72, ay - size * 0.11), (w * 0.96, ay), (w * 0.72, ay + size * 0.11)],
                        width: stroke,
                        color: c,
                    });
                }
                if matches!(kind, AccentKind::OverLeftArrow | AccentKind::OverLeftRightArrow) {
                    ops.push(MathOp::Poly {
                        pts: vec![(w * 0.28, ay - size * 0.11), (w * 0.04, ay), (w * 0.28, ay + size * 0.11)],
                        width: stroke,
                        color: c,
                    });
                }
                ascent = (-ay + size * 0.15).max(ascent);
            }
            AccentKind::UnderLeftArrow | AccentKind::UnderRightArrow => {
                let ay = b.descent + size * 0.18;
                ops.push(MathOp::Poly { pts: vec![(w * 0.04, ay), (w * 0.96, ay)], width: stroke, color: c });
                if kind == AccentKind::UnderRightArrow {
                    ops.push(MathOp::Poly {
                        pts: vec![(w * 0.72, ay - size * 0.11), (w * 0.96, ay), (w * 0.72, ay + size * 0.11)],
                        width: stroke,
                        color: c,
                    });
                } else {
                    ops.push(MathOp::Poly {
                        pts: vec![(w * 0.28, ay - size * 0.11), (w * 0.04, ay), (w * 0.28, ay + size * 0.11)],
                        width: stroke,
                        color: c,
                    });
                }
                descent = (ay + size * 0.15).max(descent);
            }
            AccentKind::Tilde => {
                let ay = y_top - size * 0.05;
                let amp = size * 0.07;
                ops.push(MathOp::Poly {
                    pts: vec![(w * 0.08, ay + amp * 0.4), (w * 0.32, ay - amp), (w * 0.68, ay + amp), (w * 0.92, ay - amp * 0.4)],
                    width: stroke,
                    color: c,
                });
                ascent = (-ay + amp + size * 0.06).max(ascent);
            }
            AccentKind::Dot | AccentKind::Ddot | AccentKind::Dddot | AccentKind::Ddddot => {
                let cnt = match kind {
                    AccentKind::Dot => 1,
                    AccentKind::Ddot => 2,
                    AccentKind::Dddot => 3,
                    _ => 4,
                };
                let r = (size * 0.08).max(1.2);
                let span = (cnt - 1) as f32 * r * 2.1;
                let x0 = (w - span) * 0.5;
                for i in 0..cnt {
                    ops.push(MathOp::Rule { x: x0 + i as f32 * r * 2.1 - r * 0.5, y: y_top - r, w: r, h: r, color: c });
                }
                ascent = (-y_top + r + size * 0.05).max(ascent);
            }
        }
        MathBox { w: b.w, ascent, descent, ops, tag: None }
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
        MathBox { w: max_w, ascent, descent, ops, tag: None }
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_matrix(
        &mut self,
        rows: &[Vec<Node>],
        left: &str,
        right: &str,
        cols: &[ColAlign],
        vbars: &[usize],
        hlines: &[usize],
        small: bool,
        tight: bool,
        aligned_pairs: bool,
        size: f32,
    ) -> MathBox {
        if rows.is_empty() {
            return MathBox::empty();
        }
        let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        let cell_sz = if small {
            (size * 0.74).max(7.5)
        } else if aligned_pairs {
            size
        } else {
            size * 0.94
        };
        let mut grid: Vec<Vec<MathBox>> = Vec::with_capacity(rows.len());
        let mut col_w = vec![0.0f32; ncols];
        let mut row_asc = Vec::with_capacity(rows.len());
        let mut row_desc = Vec::with_capacity(rows.len());

        for r in rows {
            let mut grow = Vec::with_capacity(r.len());
            let mut ra = cell_sz * 0.70;
            let mut rd = cell_sz * 0.22;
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

        let col_gap = if tight {
            size * 0.45
        } else if aligned_pairs {
            size * 0.25
        } else {
            size * 0.78
        };
        let row_gap = if tight { size * 0.16 } else { size * 0.34 };
        let rule_th = (size * 0.055).max(0.9);

        let left_bar_pad = if vbars.contains(&0) { size * 0.35 } else { 0.0 };
        let right_bar_pad = if vbars.contains(&ncols) { size * 0.35 } else { 0.0 };
        let total_w: f32 = left_bar_pad + right_bar_pad + col_w.iter().sum::<f32>() + col_gap * ncols.saturating_sub(1) as f32;
        let total_h: f32 = row_asc.iter().zip(&row_desc).map(|(a, d)| a + d).sum::<f32>()
            + row_gap * rows.len().saturating_sub(1) as f32;

        let axis = -0.28 * size;
        let top_y = axis - total_h * 0.5;
        let mut cur_y = top_y;
        let mut ops = Vec::new();

        // Draw horizontal rules (\hline)
        let mut row_tops = Vec::with_capacity(rows.len() + 1);
        for (ri, rboxes) in grid.into_iter().enumerate() {
            row_tops.push(cur_y);
            let baseline = cur_y + row_asc[ri];
            let mut cx = left_bar_pad;
            for (ci, mut b) in rboxes.into_iter().enumerate() {
                let cw = col_w[ci];
                let al = if aligned_pairs {
                    if ci % 2 == 0 { ColAlign::Right } else { ColAlign::Left }
                } else {
                    cols.get(ci).copied().unwrap_or_else(|| cols.last().copied().unwrap_or(ColAlign::Center))
                };
                let dx = match al {
                    ColAlign::Center => (cw - b.w) * 0.5,
                    ColAlign::Left => 0.0,
                    ColAlign::Right => cw - b.w,
                };
                b.shift(cx + dx, baseline);
                ops.extend(b.ops);
                cx += cw + col_gap;
            }
            cur_y += row_asc[ri] + row_desc[ri] + row_gap;
        }
        row_tops.push(cur_y - row_gap);

        for &hl in hlines {
            if let Some(&ry) = row_tops.get(hl) {
                let y_line = if hl == 0 { ry - row_gap * 0.3 } else if hl == rows.len() { ry + row_gap * 0.3 } else { ry - row_gap * 0.5 };
                ops.push(MathOp::Rule { x: 0.0, y: y_line, w: total_w, h: rule_th, color: self.color });
            }
        }
        for &vb in vbars {
            let vx = if vb == 0 {
                0.0
            } else if vb >= ncols {
                total_w - rule_th
            } else {
                left_bar_pad + col_w[..vb].iter().sum::<f32>() + col_gap * (vb as f32 - 0.5)
            };
            ops.push(MathOp::Rule { x: vx, y: top_y - row_gap * 0.25, w: rule_th, h: total_h + row_gap * 0.5, color: self.color });
        }

        let inner = MathBox {
            w: total_w,
            ascent: (total_h * 0.5 - axis).max(size * 0.72),
            descent: (total_h * 0.5 + axis).max(size * 0.24),
            ops,
            tag: None,
        };
        self.wrap_delims(inner, left, right, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lays_out_ams_packages_and_macros() {
        let fonts = Fonts::default();
        let mut env = MacroEnv::default();
        // Define document-level macros
        let _ = layout_math_with_macros(
            r"\newcommand{\R}{\mathbb{R}}\newcommand{\inner}[2]{\langle #1, #2 \rangle}\DeclareMathOperator{\Tr}{Tr}",
            &fonts,
            16.0,
            true,
            &mut env,
        );
        let samples = [
            r"x \in \R,\quad \inner{u}{v} = \Tr(u^\dagger v)",
            r"\overbrace{a + b + c}^{3\text{ terms}} = \underbrace{x + y}_{\text{sum}}",
            r"A \xrightarrow[\text{below}]{\text{above}} B \xRightarrow{\text{implies}} C",
            r"\boxed{E = mc^2} \tag{1}",
            r"\sum_{\substack{1 \le i \le n \\ i \neq j}} x_{ij}",
            r"\frac{\cancel{x} + \cancelto{0}{y}}{\textcolor{red}{a} + \textcolor{blue}{b}}",
            r"\mel{\psi}{\hat{H}}{\phi} = \dv[2]{f}{x} + \pdv{u}{x}{y}",
            r"\ce{2 H2 + O2 ->[\text{heat}] 2 H2O}",
            r"\SI{9.81e0}{\meter\per\second\squared} = \num{9.81e0}",
            r"\begin{array}{l|cr} a & b & c \\ \hline 1 & 2 & 3 \end{array}",
            r"\prescript{14}{6}{\mathrm{C}} \not\in \emptyset \lesssim \gtrsim \triangleq \llbracket x \rrbracket",
        ];
        for s in samples {
            let b = layout_math_with_macros(s, &fonts, 16.0, true, &mut env);
            assert!(b.w > 10.0 && b.ascent > 4.0 && !b.ops.is_empty(), "failed layout on {s}");
        }
        let tagged = layout_math_with_macros(r"\boxed{E = mc^2} \tag{42}", &fonts, 16.0, true, &mut env);
        assert_eq!(tagged.tag.as_deref(), Some("(42)"));
    }

    #[test]
    fn handles_malformed_and_recursive_macros_safely() {
        let fonts = Fonts::default();
        let mut env = MacroEnv::default();
        let _ = layout_math_with_macros(r"\newcommand{\loop}{\loop}\loop", &fonts, 16.0, false, &mut env);
        for weird in [r"\frac{1}{", r"\ce{->[}", r"\SI{1}{", r"\unknowncmd{x}", r"\begin{array}{l|c}"] {
            let _ = layout_math(weird, &fonts, 16.0, false);
        }
    }
}
