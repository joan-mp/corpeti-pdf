//! PostScript calculator functions (FunctionType 4), compiled to bytecode.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum V {
    R(f64),
    I(i64),
    B(bool),
}

impl V {
    #[inline]
    fn f(self) -> f64 {
        match self {
            V::R(r) => r,
            V::I(i) => i as f64,
            V::B(b) => b as i64 as f64,
        }
    }
    #[inline]
    fn i(self) -> i64 {
        match self {
            V::R(r) => r as i64,
            V::I(i) => i,
            V::B(b) => b as i64,
        }
    }
    #[inline]
    fn b(self) -> bool {
        match self {
            V::B(b) => b,
            V::I(i) => i != 0,
            V::R(r) => r != 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpCode {
    Abs, Add, Atan, Ceiling, Cos, Cvi, Cvr, Div, Exp, Floor, Idiv, Ln, Log, Mod, Mul, Neg, Round, Sin, Sqrt, Sub,
    Truncate, And, Bitshift, Eq, Ge, Gt, Le, Lt, Ne, Not, Or, Xor, Copy, Dup, Exch, Index, Pop, Roll,
}

#[derive(Clone, Copy, Debug)]
pub enum Ins {
    Push(V),
    Op(OpCode),
    /// Jump to target if the popped value is false.
    JmpIfNot(u32),
    Jmp(u32),
}

#[derive(Debug)]
pub struct PsProgram {
    pub code: Vec<Ins>,
    pub n_in: usize,
    pub n_out: usize,
}

pub(crate) enum Node {
    V(V),
    Op(OpCode),
    If,
    IfElse,
    Block(Vec<Node>),
}

fn opcode(t: &[u8]) -> Option<OpCode> {
    use OpCode::*;
    Some(match t {
        b"abs" => Abs,
        b"add" => Add,
        b"atan" => Atan,
        b"ceiling" => Ceiling,
        b"cos" => Cos,
        b"cvi" => Cvi,
        b"cvr" => Cvr,
        b"div" => Div,
        b"exp" => Exp,
        b"floor" => Floor,
        b"idiv" => Idiv,
        b"ln" => Ln,
        b"log" => Log,
        b"mod" => Mod,
        b"mul" => Mul,
        b"neg" => Neg,
        b"round" => Round,
        b"sin" => Sin,
        b"sqrt" => Sqrt,
        b"sub" => Sub,
        b"truncate" => Truncate,
        b"and" => And,
        b"bitshift" => Bitshift,
        b"eq" => Eq,
        b"ge" => Ge,
        b"gt" => Gt,
        b"le" => Le,
        b"lt" => Lt,
        b"ne" => Ne,
        b"not" => Not,
        b"or" => Or,
        b"xor" => Xor,
        b"copy" => Copy,
        b"dup" => Dup,
        b"exch" => Exch,
        b"index" => Index,
        b"pop" => Pop,
        b"roll" => Roll,
        _ => return None,
    })
}

pub(crate) fn parse_block(src: &[u8], pos: &mut usize, depth: u32) -> Option<Vec<Node>> {
    if depth > 100 {
        return None;
    }
    let mut out = Vec::new();
    while *pos < src.len() {
        let c = src[*pos];
        if c.is_ascii_whitespace() || c == 0 {
            *pos += 1;
            continue;
        }
        if c == b'%' {
            while *pos < src.len() && src[*pos] != b'\n' && src[*pos] != b'\r' {
                *pos += 1;
            }
            continue;
        }
        if c == b'{' {
            *pos += 1;
            out.push(Node::Block(parse_block(src, pos, depth + 1)?));
            continue;
        }
        if c == b'}' {
            *pos += 1;
            return Some(out);
        }
        let s = *pos;
        while *pos < src.len() && !src[*pos].is_ascii_whitespace() && src[*pos] != b'{' && src[*pos] != b'}' {
            *pos += 1;
        }
        let t = &src[s..*pos];
        match t {
            b"true" => out.push(Node::V(V::B(true))),
            b"false" => out.push(Node::V(V::B(false))),
            b"if" => out.push(Node::If),
            b"ifelse" => out.push(Node::IfElse),
            _ => {
                if let Some(op) = opcode(t) {
                    out.push(Node::Op(op));
                } else {
                    match crate::parse::parse_num(t) {
                        Some(crate::parse::Num::Int(i)) => out.push(Node::V(V::I(i))),
                        Some(crate::parse::Num::Real(r)) => out.push(Node::V(V::R(r))),
                        None => {
                            // Exponent notation and other forms.
                            let s = std::str::from_utf8(t).ok()?;
                            out.push(Node::V(V::R(s.parse().ok()?)));
                        }
                    }
                }
            }
        }
    }
    Some(out)
}

/// The body of a function: its first block.
pub(crate) fn parse(src: &[u8]) -> Option<Vec<Node>> {
    match parse_block(src, &mut 0, 0)?.into_iter().next()? {
        Node::Block(b) => Some(b),
        _ => None,
    }
}

fn flatten(nodes: &[Node], code: &mut Vec<Ins>) -> Option<()> {
    let mut pending: Vec<&[Node]> = Vec::new();
    for n in nodes {
        match n {
            Node::Block(b) => pending.push(b),
            Node::If => {
                let body = pending.pop()?;
                pending.clear();
                let at = code.len();
                code.push(Ins::JmpIfNot(0));
                flatten(body, code)?;
                code[at] = Ins::JmpIfNot(code.len() as u32);
            }
            Node::IfElse => {
                let b2 = pending.pop()?;
                let b1 = pending.pop()?;
                pending.clear();
                let at = code.len();
                code.push(Ins::JmpIfNot(0));
                flatten(b1, code)?;
                let j = code.len();
                code.push(Ins::Jmp(0));
                code[at] = Ins::JmpIfNot(code.len() as u32);
                flatten(b2, code)?;
                code[j] = Ins::Jmp(code.len() as u32);
            }
            Node::V(v) => code.push(Ins::Push(*v)),
            Node::Op(o) => code.push(Ins::Op(*o)),
        }
    }
    Some(())
}

const STACK: usize = 128;

impl PsProgram {
    #[cfg(test)]
    pub fn compile(src: &[u8], n_in: usize, n_out: usize) -> Option<PsProgram> {
        Self::new(&parse(src)?, n_in, n_out)
    }

    pub(crate) fn new(body: &[Node], n_in: usize, n_out: usize) -> Option<PsProgram> {
        let mut code = Vec::new();
        flatten(body, &mut code)?;
        Some(PsProgram { code, n_in, n_out })
    }

    pub fn run(&self, input: &[f64], out: &mut [f64]) {
        let mut st = [V::R(0.0); STACK];
        let mut sp = 0usize;
        for &x in input {
            if sp < STACK {
                st[sp] = V::R(x);
                sp += 1;
            }
        }
        let code = &self.code;
        let mut pc = 0usize;
        macro_rules! pop {
            () => {{
                if sp == 0 {
                    return self.finish(&st, 0, out);
                }
                sp -= 1;
                st[sp]
            }};
        }
        macro_rules! push {
            ($v:expr) => {{
                if sp >= STACK {
                    return self.finish(&st, sp, out);
                }
                st[sp] = $v;
                sp += 1;
            }};
        }
        while pc < code.len() {
            let ins = code[pc];
            pc += 1;
            match ins {
                Ins::Push(v) => push!(v),
                Ins::Jmp(t) => pc = t as usize,
                Ins::JmpIfNot(t) => {
                    if !pop!().b() {
                        pc = t as usize;
                    }
                }
                Ins::Op(op) => {
                    use OpCode::*;
                    match op {
                        Add | Sub | Mul => {
                            let b = pop!();
                            let a = pop!();
                            push!(match (a, b) {
                                (V::I(x), V::I(y)) => match op {
                                    Add => x.checked_add(y).map(V::I).unwrap_or(V::R(x as f64 + y as f64)),
                                    Sub => x.checked_sub(y).map(V::I).unwrap_or(V::R(x as f64 - y as f64)),
                                    _ => x.checked_mul(y).map(V::I).unwrap_or(V::R(x as f64 * y as f64)),
                                },
                                _ => {
                                    let (x, y) = (a.f(), b.f());
                                    V::R(match op {
                                        Add => x + y,
                                        Sub => x - y,
                                        _ => x * y,
                                    })
                                }
                            })
                        }
                        Div => {
                            let b = pop!().f();
                            let a = pop!().f();
                            push!(V::R(if b == 0.0 { 0.0 } else { a / b }))
                        }
                        Idiv | Mod => {
                            let b = pop!().i();
                            let a = pop!().i();
                            push!(V::I(if b == 0 {
                                0
                            } else if op == Idiv {
                                a.wrapping_div(b)
                            } else {
                                a.wrapping_rem(b)
                            }))
                        }
                        Neg => {
                            let a = pop!();
                            push!(match a {
                                V::I(i) => V::I(i.wrapping_neg()),
                                v => V::R(-v.f()),
                            })
                        }
                        Abs => {
                            let a = pop!();
                            push!(match a {
                                V::I(i) => V::I(i.wrapping_abs()),
                                v => V::R(v.f().abs()),
                            })
                        }
                        Ceiling | Floor | Round | Truncate => {
                            let a = pop!();
                            push!(match a {
                                V::I(i) => V::I(i),
                                v => {
                                    let x = v.f();
                                    V::R(match op {
                                        Ceiling => x.ceil(),
                                        Floor => x.floor(),
                                        Round => (x + 0.5).floor(),
                                        _ => x.trunc(),
                                    })
                                }
                            })
                        }
                        Sqrt => {
                            let a = pop!().f();
                            push!(V::R(a.max(0.0).sqrt()))
                        }
                        Sin | Cos => {
                            let turn = if op == Sin { 0.0 } else { 1.0 };
                            push!(V::R(crate::psc::sin_deg(pop!().f(), turn)))
                        }
                        Atan => {
                            let den = pop!().f();
                            let num = pop!().f();
                            let mut d = num.atan2(den).to_degrees();
                            if d < 0.0 {
                                d += 360.0;
                            }
                            push!(V::R(d))
                        }
                        Exp => {
                            let e = pop!().f();
                            let b = pop!().f();
                            push!(V::R(b.powf(e)))
                        }
                        Ln => {
                            let a = pop!().f();
                            push!(V::R(if a > 0.0 { a.ln() } else { 0.0 }))
                        }
                        Log => {
                            let a = pop!().f();
                            push!(V::R(if a > 0.0 { a.log10() } else { 0.0 }))
                        }
                        Cvi => {
                            let a = pop!();
                            push!(V::I(a.f().trunc() as i64))
                        }
                        Cvr => {
                            let a = pop!();
                            push!(V::R(a.f()))
                        }
                        Eq | Ne | Ge | Gt | Le | Lt => {
                            let b = pop!();
                            let a = pop!();
                            let r = match (a, b) {
                                (V::B(x), V::B(y)) => match op {
                                    Eq => x == y,
                                    Ne => x != y,
                                    _ => false,
                                },
                                _ => {
                                    let (x, y) = (a.f(), b.f());
                                    match op {
                                        Eq => x == y,
                                        Ne => x != y,
                                        Ge => x >= y,
                                        Gt => x > y,
                                        Le => x <= y,
                                        _ => x < y,
                                    }
                                }
                            };
                            push!(V::B(r))
                        }
                        And | Or | Xor => {
                            let b = pop!();
                            let a = pop!();
                            push!(match (a, b) {
                                (V::B(x), V::B(y)) => V::B(match op {
                                    And => x & y,
                                    Or => x | y,
                                    _ => x ^ y,
                                }),
                                _ => {
                                    let (x, y) = (a.i(), b.i());
                                    V::I(match op {
                                        And => x & y,
                                        Or => x | y,
                                        _ => x ^ y,
                                    })
                                }
                            })
                        }
                        Not => {
                            let a = pop!();
                            push!(match a {
                                V::B(b) => V::B(!b),
                                v => V::I(!v.i()),
                            })
                        }
                        Bitshift => {
                            let s = pop!().i();
                            let a = pop!().i();
                            push!(V::I(if s >= 0 { a.wrapping_shl(s as u32) } else { a.wrapping_shr((-s) as u32) }))
                        }
                        Dup => {
                            if sp == 0 {
                                return self.finish(&st, sp, out);
                            }
                            let a = st[sp - 1];
                            push!(a)
                        }
                        Exch => {
                            if sp < 2 {
                                return self.finish(&st, sp, out);
                            }
                            st.swap(sp - 1, sp - 2);
                        }
                        Pop => {
                            pop!();
                        }
                        Copy => {
                            let n = pop!().i();
                            if n < 0 || n as usize > sp || sp + n as usize > STACK {
                                return self.finish(&st, sp, out);
                            }
                            let n = n as usize;
                            for k in 0..n {
                                st[sp + k] = st[sp - n + k];
                            }
                            sp += n;
                        }
                        Index => {
                            let n = pop!().i();
                            if n < 0 || n as usize >= sp {
                                return self.finish(&st, sp, out);
                            }
                            let v = st[sp - 1 - n as usize];
                            push!(v)
                        }
                        Roll => {
                            let j = pop!().i();
                            let n = pop!().i();
                            if n <= 0 || n as usize > sp {
                                if n == 0 {
                                    continue;
                                }
                                return self.finish(&st, sp, out);
                            }
                            let n = n as usize;
                            let j = j.rem_euclid(n as i64) as usize;
                            st[sp - n..sp].rotate_right(j);
                        }
                    }
                }
            }
        }
        self.finish(&st, sp, out)
    }

    fn finish(&self, st: &[V], sp: usize, out: &mut [f64]) {
        let n = out.len();
        for (j, o) in out.iter_mut().enumerate() {
            // Outputs are the top n values, in order.
            let idx = (sp as isize) - (n as isize) + j as isize;
            *o = if idx >= 0 { st[idx as usize].f() } else { 0.0 };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn basic() {
        let p = PsProgram::compile(b"{ 2 copy mul 3 1 roll add }", 2, 2).unwrap();
        let mut o = [0.0; 2];
        p.run(&[3.0, 4.0], &mut o);
        assert_eq!(o, [12.0, 7.0]);
        let p = PsProgram::compile(b"{ dup 0.5 gt { pop 1 } { pop 0 } ifelse }", 1, 1).unwrap();
        p.run(&[0.7], &mut o[..1]);
        assert_eq!(o[0], 1.0);
        p.run(&[0.2], &mut o[..1]);
        assert_eq!(o[0], 0.0);
    }
}

/// Whether the program certainly takes more from the stack than there is.
pub(crate) fn underflows(body: &[Node], n_in: usize) -> bool {
    /// Stack depth afterwards; Err(true): underflow, Err(false): unknown.
    fn run(b: &[Node], mut d: usize) -> Result<usize, bool> {
        let mut last: Option<&Node> = None;
        let mut blocks: Vec<&[Node]> = Vec::new();
        for n in b {
            let (need, give) = match n {
                Node::V(_) => (0, 1),
                Node::Block(b) => {
                    blocks.push(b);
                    (0, 0)
                }
                Node::If | Node::IfElse => {
                    d = d.checked_sub(1).ok_or(true)?;
                    let k = if matches!(n, Node::If) { 1 } else { 2 };
                    let from = blocks.len().checked_sub(k).ok_or(true)?;
                    let a = run(blocks[from], d)?;
                    let b = if k == 2 { run(blocks[from + 1], d)? } else { d };
                    if a != b {
                        return Err(false);
                    }
                    d = a;
                    blocks.truncate(from);
                    (0, 0)
                }
                Node::Op(op) => {
                    use OpCode::*;
                    match op {
                        Abs | Ceiling | Cos | Cvi | Cvr | Floor | Ln | Log | Neg | Round | Sin | Sqrt | Truncate | Not => (1, 1),
                        Add | Atan | Div | Exp | Idiv | Mod | Mul | Sub | And | Bitshift | Eq | Ge | Gt | Le | Lt | Ne | Or | Xor => (2, 1),
                        Dup => (1, 2),
                        Exch => (2, 2),
                        Pop => (1, 0),
                        Index => (1, 1),
                        Roll => (2, 0),
                        Copy => match last {
                            Some(Node::V(V::I(n))) if *n >= 0 && *n < 100 => (1 + *n as usize, 2 * *n as usize),
                            _ => return Err(false),
                        },
                    }
                }
            };
            d = d.checked_sub(need).ok_or(true)? + give;
            last = Some(n);
        }
        Ok(d)
    }
    run(body, n_in) == Err(true)
}
