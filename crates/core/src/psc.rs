//! PostScript calculator functions compiled for bulk evaluation.
//!
//! 1. The program is executed symbolically (static stack simulation) into an
//!    SSA expression graph; `if`/`ifelse` become selects. Nodes are hash-consed,
//!    constant-folded and put in canonical form, so textually different but
//!    equivalent code yields identical graphs.
//! 2. The stack state after each top-level conditional is a "state vector".
//!    Consecutive transitions that compute the same function (compared by a
//!    structural hash over state slots) are rerolled into a loop.
//! 3. Code runs over 16 lanes at a time. Loops keep lanes busy with fresh
//!    points as others finish, and finish early when the state enters a cycle
//!    (Brent), exactly: the remaining iterations are resolved from the cycle,
//!    and counter-like slots (v' = v + f(rest)) are summed in closed form.
//!
//! Anything that cannot be analysed statically (data-dependent stack depth,
//! non-constant `index`/`roll`/`copy`) makes `compile` return None and callers
//! fall back to the bytecode interpreter.

use crate::ps::{parse_block, Node, OpCode, V};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Op {
    Neg,
    Abs,
    Sqrt,
    Sin,
    Cos,
    Ln,
    Log,
    Floor,
    Ceil,
    Round,
    Trunc,
    BNot,
    INot,
    Add,
    Sub,
    Mul,
    Div,
    Idiv,
    Mod,
    Atan,
    Pow,
    Lt,
    Le,
    Eq,
    Ne,
    BAnd,
    BOr,
    BXor,
    IAnd,
    IOr,
    IXor,
    Shift,
    False,
    Sel,
}

impl Op {
    fn arity(self) -> usize {
        use Op::*;
        match self {
            Neg | Abs | Sqrt | Sin | Cos | Ln | Log | Floor | Ceil | Round | Trunc | BNot | INot => 1,
            Sel => 3,
            False => 0,
            _ => 2,
        }
    }
    fn commutative(self) -> bool {
        use Op::*;
        matches!(self, Add | Mul | Eq | Ne | BAnd | BOr | BXor | IAnd | IOr | IXor)
    }
}

#[inline(always)]
fn ap(op: Op, a: f64, b: f64, c: f64) -> f64 {
    use Op::*;
    let bf = |x: bool| x as u8 as f64;
    match op {
        Neg => -a,
        Abs => a.abs(),
        Sqrt => a.max(0.0).sqrt(),
        Sin => a.to_radians().sin(),
        Cos => a.to_radians().cos(),
        Ln => {
            if a > 0.0 {
                a.ln()
            } else {
                0.0
            }
        }
        Log => {
            if a > 0.0 {
                a.log10()
            } else {
                0.0
            }
        }
        Floor => a.floor(),
        Ceil => a.ceil(),
        Round => (a + 0.5).floor(),
        Trunc => a.trunc(),
        BNot => bf(a == 0.0),
        INot => !(a as i64) as f64,
        Add => a + b,
        Sub => a - b,
        Mul => a * b,
        Div => {
            if b == 0.0 {
                0.0
            } else {
                a / b
            }
        }
        Idiv => {
            let (x, y) = (a as i64, b as i64);
            if y == 0 {
                0.0
            } else {
                x.wrapping_div(y) as f64
            }
        }
        Mod => {
            let (x, y) = (a as i64, b as i64);
            if y == 0 {
                0.0
            } else {
                x.wrapping_rem(y) as f64
            }
        }
        Atan => {
            let mut d = a.atan2(b).to_degrees();
            if d < 0.0 {
                d += 360.0;
            }
            d
        }
        Pow => a.powf(b),
        Lt => bf(a < b),
        Le => bf(a <= b),
        Eq => bf(a == b),
        Ne => bf(a != b),
        BAnd => bf(a != 0.0 && b != 0.0),
        BOr => bf(a != 0.0 || b != 0.0),
        BXor => bf((a != 0.0) != (b != 0.0)),
        IAnd => ((a as i64) & (b as i64)) as f64,
        IOr => ((a as i64) | (b as i64)) as f64,
        IXor => ((a as i64) ^ (b as i64)) as f64,
        Shift => {
            let (x, s) = (a as i64, b as i64);
            (if s >= 0 { x.wrapping_shl(s as u32) } else { x.wrapping_shr((-s) as u32) }) as f64
        }
        False => 0.0,
        Sel => {
            if a != 0.0 {
                b
            } else {
                c
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum E {
    In(u32),
    /// Constant: bits and whether it is a boolean.
    K(u64, bool),
    Op(Op, u32, u32, u32),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Num,
    Bool,
}

const MAX_NODES: usize = 8_000_000;

#[derive(Default)]
struct G {
    e: Vec<E>,
    k: Vec<Kind>,
    map: HashMap<E, u32>,
}

impl G {
    fn node(&mut self, e: E, k: Kind) -> Option<u32> {
        if let Some(&i) = self.map.get(&e) {
            return Some(i);
        }
        if self.e.len() >= MAX_NODES {
            return None;
        }
        let i = self.e.len() as u32;
        self.e.push(e);
        self.k.push(k);
        self.map.insert(e, i);
        Some(i)
    }
    fn konst(&mut self, v: f64, k: Kind) -> Option<u32> {
        self.node(E::K(v.to_bits(), k == Kind::Bool), k)
    }
    fn cval(&self, i: u32) -> Option<f64> {
        match self.e[i as usize] {
            E::K(b, _) => Some(f64::from_bits(b)),
            _ => None,
        }
    }
    fn op(&mut self, op: Op, mut a: u32, mut b: u32, c: u32) -> Option<u32> {
        use Op::*;
        let kind = match op {
            Lt | Le | Eq | Ne | BAnd | BOr | BXor | BNot | False => Kind::Bool,
            Sel => self.k[b as usize],
            _ => Kind::Num,
        };
        let n = op.arity();
        let ca = if n >= 1 { self.cval(a) } else { Some(0.0) };
        let cb = if n >= 2 { self.cval(b) } else { Some(0.0) };
        let cc = if n >= 3 { self.cval(c) } else { Some(0.0) };
        if let (Some(x), Some(y), Some(z)) = (ca, cb, cc) {
            return self.konst(ap(op, x, y, z), kind);
        }
        match op {
            Sel => {
                if b == c {
                    return Some(b);
                }
                if let Some(cv) = ca {
                    return Some(if cv != 0.0 { b } else { c });
                }
            }
            Mul => {
                if ca == Some(1.0) {
                    return Some(b);
                }
                if cb == Some(1.0) {
                    return Some(a);
                }
            }
            _ => {}
        }
        if op.commutative() && a > b {
            std::mem::swap(&mut a, &mut b);
        }
        let (b, c) = (if n >= 2 { b } else { 0 }, if n >= 3 { c } else { 0 });
        self.node(E::Op(op, a, b, c), kind)
    }
}

/// Static stack simulation.
fn sim(g: &mut G, nodes: &[Node], st: &mut Vec<u32>, top: bool, snaps: &mut Vec<Vec<u32>>) -> Option<()> {
    let mut pending: Vec<&[Node]> = Vec::new();
    macro_rules! pop {
        () => {
            st.pop()?
        };
    }
    for n in nodes {
        match n {
            Node::V(v) => {
                let id = match *v {
                    V::R(r) => g.konst(r, Kind::Num)?,
                    V::I(i) => g.konst(i as f64, Kind::Num)?,
                    V::B(b) => g.konst(b as u8 as f64, Kind::Bool)?,
                };
                st.push(id);
            }
            Node::Block(b) => pending.push(b),
            Node::If => {
                let body = pending.pop()?;
                pending.clear();
                let cond = pop!();
                let mut s2 = st.clone();
                sim(g, body, &mut s2, false, snaps)?;
                if s2.len() != st.len() {
                    return None;
                }
                for i in 0..st.len() {
                    if s2[i] != st[i] {
                        if g.k[s2[i] as usize] != g.k[st[i] as usize] {
                            return None;
                        }
                        st[i] = g.op(Op::Sel, cond, s2[i], st[i])?;
                    }
                }
                if top {
                    snaps.push(st.clone());
                }
            }
            Node::IfElse => {
                let b2 = pending.pop()?;
                let b1 = pending.pop()?;
                pending.clear();
                let cond = pop!();
                let mut s1 = st.clone();
                let mut s2 = st.clone();
                sim(g, b1, &mut s1, false, snaps)?;
                sim(g, b2, &mut s2, false, snaps)?;
                if s1.len() != s2.len() {
                    return None;
                }
                st.clear();
                for i in 0..s1.len() {
                    if g.k[s1[i] as usize] != g.k[s2[i] as usize] {
                        return None;
                    }
                    let v = g.op(Op::Sel, cond, s1[i], s2[i])?;
                    st.push(v);
                }
                if top {
                    snaps.push(st.clone());
                }
            }
            Node::Op(op) => {
                use OpCode::*;
                match op {
                    Add | Sub | Mul | Div | Idiv | Mod | Atan | Exp | Bitshift => {
                        let b = pop!();
                        let a = pop!();
                        let o = match op {
                            Add => Op::Add,
                            Sub => Op::Sub,
                            Mul => Op::Mul,
                            Div => Op::Div,
                            Idiv => Op::Idiv,
                            Mod => Op::Mod,
                            Atan => Op::Atan,
                            Exp => Op::Pow,
                            _ => Op::Shift,
                        };
                        st.push(g.op(o, a, b, 0)?);
                    }
                    Eq | Ne | Ge | Gt | Le | Lt => {
                        let b = pop!();
                        let a = pop!();
                        let both_bool = g.k[a as usize] == Kind::Bool && g.k[b as usize] == Kind::Bool;
                        let v = match op {
                            Eq => g.op(Op::Eq, a, b, 0)?,
                            Ne => g.op(Op::Ne, a, b, 0)?,
                            _ if both_bool => g.konst(0.0, Kind::Bool)?,
                            Lt => g.op(Op::Lt, a, b, 0)?,
                            Le => g.op(Op::Le, a, b, 0)?,
                            Gt => g.op(Op::Lt, b, a, 0)?,
                            _ => g.op(Op::Le, b, a, 0)?,
                        };
                        st.push(v);
                    }
                    And | Or | Xor => {
                        let b = pop!();
                        let a = pop!();
                        let both_bool = g.k[a as usize] == Kind::Bool && g.k[b as usize] == Kind::Bool;
                        let o = match (op, both_bool) {
                            (And, true) => Op::BAnd,
                            (Or, true) => Op::BOr,
                            (Xor, true) => Op::BXor,
                            (And, false) => Op::IAnd,
                            (Or, false) => Op::IOr,
                            _ => Op::IXor,
                        };
                        st.push(g.op(o, a, b, 0)?);
                    }
                    Not => {
                        let a = pop!();
                        let o = if g.k[a as usize] == Kind::Bool { Op::BNot } else { Op::INot };
                        st.push(g.op(o, a, 0, 0)?);
                    }
                    Abs | Ceiling | Cos | Cvi | Floor | Ln | Log | Neg | Round | Sin | Sqrt | Truncate => {
                        let a = pop!();
                        let o = match op {
                            Abs => Op::Abs,
                            Ceiling => Op::Ceil,
                            Cos => Op::Cos,
                            Cvi | Truncate => Op::Trunc,
                            Floor => Op::Floor,
                            Ln => Op::Ln,
                            Log => Op::Log,
                            Neg => Op::Neg,
                            Round => Op::Round,
                            Sin => Op::Sin,
                            _ => Op::Sqrt,
                        };
                        st.push(g.op(o, a, 0, 0)?);
                    }
                    Cvr => {
                        let a = pop!();
                        // Booleans become numbers.
                        if g.k[a as usize] == Kind::Bool {
                            return None;
                        }
                        st.push(a);
                    }
                    Dup => {
                        let a = *st.last()?;
                        st.push(a);
                    }
                    Exch => {
                        let n = st.len();
                        if n < 2 {
                            return None;
                        }
                        st.swap(n - 1, n - 2);
                    }
                    Pop => {
                        pop!();
                    }
                    Copy => {
                        let n = g.cval(pop!())?;
                        if n < 0.0 || n as usize > st.len() {
                            return None;
                        }
                        let n = n as usize;
                        let s = st.len() - n;
                        for k in 0..n {
                            st.push(st[s + k]);
                        }
                    }
                    Index => {
                        let n = g.cval(pop!())?;
                        if n < 0.0 || n as usize >= st.len() {
                            return None;
                        }
                        let v = st[st.len() - 1 - n as usize];
                        st.push(v);
                    }
                    Roll => {
                        let j = g.cval(pop!())? as i64;
                        let n = g.cval(pop!())? as i64;
                        if n < 0 || n as usize > st.len() {
                            return None;
                        }
                        if n > 0 {
                            let len = st.len();
                            st[len - n as usize..].rotate_right(j.rem_euclid(n) as usize);
                        }
                    }
                }
            }
        }
        if st.len() > 1000 {
            return None;
        }
    }
    Some(())
}

#[inline]
fn mix(a: u64, b: u64) -> u64 {
    let mut x = a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b.rotate_left(29) ^ 0xD6E8_FEB8_6659_FD93;
    x ^= x >> 32;
    x = x.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    x ^= x >> 29;
    x.wrapping_add(b)
}

/// Structural hash of `id` as a function of the slots in `leaf`.
fn shape(g: &G, root: u32, leaf: &HashMap<u32, u32>, memo: &mut HashMap<u32, u64>, budget: &mut usize) -> Option<u64> {
    // Iterative post-order.
    let mut stack: Vec<(u32, bool)> = vec![(root, false)];
    while let Some((id, done)) = stack.pop() {
        if memo.contains_key(&id) {
            continue;
        }
        if let Some(&s) = leaf.get(&id) {
            memo.insert(id, mix(1, s as u64));
            continue;
        }
        match g.e[id as usize] {
            E::In(i) => {
                memo.insert(id, mix(2, i as u64));
            }
            E::K(b, isb) => {
                memo.insert(id, mix(3, b ^ (isb as u64) << 63));
            }
            E::Op(op, a, b, c) => {
                let n = op.arity();
                let kids = [a, b, c];
                if !done {
                    if *budget == 0 {
                        return None;
                    }
                    *budget -= 1;
                    stack.push((id, true));
                    for &k in &kids[..n] {
                        stack.push((k, false));
                    }
                } else {
                    let mut hs = [0u64; 3];
                    for i in 0..n {
                        hs[i] = memo[&kids[i]];
                    }
                    if op.commutative() && hs[0] > hs[1] {
                        hs.swap(0, 1);
                    }
                    let mut h = mix(4, op as u64);
                    for &x in &hs[..n] {
                        h = mix(h, x);
                    }
                    memo.insert(id, h);
                }
            }
        }
    }
    memo.get(&root).copied()
}

// ---------------------------------------------------------------------------
// Register code

const L: usize = 16;

#[derive(Clone, Copy, Debug)]
struct Ins {
    op: Op,
    a: u32,
    b: u32,
    c: u32,
}

#[derive(Debug)]
struct Code {
    n_in: usize,
    consts: Vec<f64>,
    ins: Vec<Ins>,
    outs: Vec<u32>,
}

impl Code {
    /// Build code computing `roots` from the values in `leaves`.
    fn build(g: &G, leaves: &[u32], roots: &[u32]) -> Option<Code> {
        let mut reg: HashMap<u32, u32> = HashMap::new();
        for (i, &l) in leaves.iter().enumerate() {
            reg.entry(l).or_insert(i as u32);
        }
        let n_in = leaves.len();
        // Collect constants and ops in post-order.
        let mut consts: Vec<f64> = Vec::new();
        let mut const_ids: Vec<u32> = Vec::new();
        let mut order: Vec<u32> = Vec::new();
        let mut seen: HashMap<u32, ()> = HashMap::new();
        for &r in roots {
            let mut stack: Vec<(u32, bool)> = vec![(r, false)];
            while let Some((id, done)) = stack.pop() {
                if reg.contains_key(&id) || (!done && seen.contains_key(&id)) {
                    continue;
                }
                match g.e[id as usize] {
                    E::In(_) => return None,
                    E::K(b, _) => {
                        seen.insert(id, ());
                        consts.push(f64::from_bits(b));
                        const_ids.push(id);
                    }
                    E::Op(op, a, b, c) => {
                        if done {
                            order.push(id);
                        } else {
                            seen.insert(id, ());
                            stack.push((id, true));
                            let kids = [a, b, c];
                            for &k in kids[..op.arity()].iter().rev() {
                                stack.push((k, false));
                            }
                        }
                    }
                }
                if order.len() > MAX_NODES {
                    return None;
                }
            }
        }
        for (i, &id) in const_ids.iter().enumerate() {
            reg.insert(id, (n_in + i) as u32);
        }
        let base = n_in + consts.len();
        let mut ins = Vec::with_capacity(order.len());
        for (k, &id) in order.iter().enumerate() {
            let E::Op(op, a, b, c) = g.e[id as usize] else { unreachable!() };
            let n = op.arity();
            let r = |x: u32| reg[&x];
            ins.push(Ins { op, a: if n >= 1 { r(a) } else { 0 }, b: if n >= 2 { r(b) } else { 0 }, c: if n >= 3 { r(c) } else { 0 } });
            reg.insert(id, (base + k) as u32);
        }
        let outs = roots.iter().map(|r| reg[r]).collect();
        Some(Code { n_in, consts, ins, outs })
    }

    fn n_regs(&self) -> usize {
        self.n_in + self.consts.len() + self.ins.len()
    }

    fn new_regs(&self) -> Vec<f64> {
        let mut r = vec![0.0; self.n_regs() * L];
        for (i, &v) in self.consts.iter().enumerate() {
            r[(self.n_in + i) * L..][..L].fill(v);
        }
        r
    }

    #[inline]
    fn exec(&self, r: &mut [f64]) {
        let base = self.n_in + self.consts.len();
        for (k, ins) in self.ins.iter().enumerate() {
            let (lo, hi) = r.split_at_mut((base + k) * L);
            let dst: &mut [f64; L] = (&mut hi[..L]).try_into().unwrap();
            let a: &[f64; L] = (&lo[ins.a as usize * L..][..L]).try_into().unwrap();
            macro_rules! bin {
                ($f:expr) => {{
                    let b: &[f64; L] = (&lo[ins.b as usize * L..][..L]).try_into().unwrap();
                    for l in 0..L {
                        dst[l] = $f(a[l], b[l]);
                    }
                }};
            }
            macro_rules! un {
                ($f:expr) => {{
                    for l in 0..L {
                        dst[l] = $f(a[l]);
                    }
                }};
            }
            match ins.op {
                Op::Add => bin!(|x: f64, y: f64| x + y),
                Op::Sub => bin!(|x: f64, y: f64| x - y),
                Op::Mul => bin!(|x: f64, y: f64| x * y),
                Op::Lt => bin!(|x: f64, y: f64| (x < y) as u8 as f64),
                Op::Le => bin!(|x: f64, y: f64| (x <= y) as u8 as f64),
                Op::Neg => un!(|x: f64| -x),
                Op::Abs => un!(|x: f64| x.abs()),
                Op::Sqrt => un!(|x: f64| x.max(0.0).sqrt()),
                Op::Sel => {
                    let b: &[f64; L] = (&lo[ins.b as usize * L..][..L]).try_into().unwrap();
                    let c: &[f64; L] = (&lo[ins.c as usize * L..][..L]).try_into().unwrap();
                    for l in 0..L {
                        dst[l] = if a[l] != 0.0 { b[l] } else { c[l] };
                    }
                }
                op => {
                    let n = op.arity();
                    for l in 0..L {
                        let b = if n >= 2 { lo[ins.b as usize * L + l] } else { 0.0 };
                        dst[l] = ap(op, a[l], b, 0.0);
                    }
                }
            }
        }
    }

    /// Run over `pts` points: `inp` is pts x n_in, `out` is pts x outs.len().
    fn run_many(&self, inp: &[f64], out: &mut [f64], pts: usize) {
        let mut r = self.new_regs();
        let (ni, no) = (self.n_in, self.outs.len());
        let mut p = 0;
        while p < pts {
            let n = (pts - p).min(L);
            for l in 0..n {
                for s in 0..ni {
                    r[s * L + l] = inp[(p + l) * ni + s];
                }
            }
            self.exec(&mut r);
            for l in 0..n {
                for (s, &o) in self.outs.iter().enumerate() {
                    out[(p + l) * no + s] = r[o as usize * L + l];
                }
            }
            p += n;
        }
    }
}

enum Seg {
    Straight(Code),
    Loop { body: Code, count: u64, core: Vec<usize>, acc: Vec<usize> },
}

impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Compiled({} segments, {} loops)", self.segs.len(), self.loops())
    }
}

pub struct Compiled {
    n_in: usize,
    n_out: usize,
    segs: Vec<Seg>,
    /// Width of the state vector entering each segment.
    widths: Vec<usize>,
}

const MIN_RUN: usize = 16;
const MAX_CORE: usize = 32;

impl Compiled {
    pub fn compile(src: &[u8], n_in: usize, n_out: usize) -> Option<Compiled> {
        let mut pos = 0;
        let top = parse_block(src, &mut pos, 0)?;
        let body = match top.into_iter().next()? {
            Node::Block(b) => b,
            _ => return None,
        };
        let mut g = G::default();
        let inputs: Vec<u32> = (0..n_in).map(|i| g.node(E::In(i as u32), Kind::Num)).collect::<Option<_>>()?;
        let mut st = inputs.clone();
        let mut snaps: Vec<Vec<u32>> = Vec::new();
        sim(&mut g, &body, &mut st, true, &mut snaps)?;
        // Outputs: the top n_out values (missing ones are 0).
        let mut outs = Vec::with_capacity(n_out);
        for j in 0..n_out {
            let idx = st.len() as isize - n_out as isize + j as isize;
            outs.push(if idx >= 0 { st[idx as usize] } else { g.konst(0.0, Kind::Num)? });
        }

        // Transition shapes between consecutive snapshots.
        let mut shapes: Vec<Option<Vec<u64>>> = Vec::with_capacity(snaps.len());
        for k in 0..snaps.len().saturating_sub(1) {
            let (a, b) = (&snaps[k], &snaps[k + 1]);
            if a.len() != b.len() || a.is_empty() {
                shapes.push(None);
                continue;
            }
            let mut leaf = HashMap::with_capacity(a.len());
            for (i, &id) in a.iter().enumerate() {
                leaf.entry(id).or_insert(i as u32);
            }
            let mut memo = HashMap::new();
            let mut budget = 20_000usize;
            let v: Option<Vec<u64>> = b.iter().map(|&r| shape(&g, r, &leaf, &mut memo, &mut budget)).collect();
            shapes.push(v);
        }
        // Runs of identical transitions.
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut k = 0;
        while k < shapes.len() {
            if shapes[k].is_none() {
                k += 1;
                continue;
            }
            let mut e = k + 1;
            while e < shapes.len() && shapes[e] == shapes[k] {
                e += 1;
            }
            if e - k >= MIN_RUN {
                runs.push((k, e));
            }
            k = e;
        }

        let mut segs = Vec::new();
        let mut widths = Vec::new();
        let mut prev: Vec<u32> = inputs.clone();
        let mut ok = true;
        for &(a, b) in &runs {
            let (sa, sa1, sb) = (&snaps[a], &snaps[a + 1], &snaps[b]);
            let Some(pro) = Code::build(&g, &prev, sa) else {
                ok = false;
                break;
            };
            let Some(body) = Code::build(&g, sa, sa1) else {
                ok = false;
                break;
            };
            let (core, acc) = classify(&g, sa, sa1);
            widths.push(prev.len());
            segs.push(Seg::Straight(pro));
            widths.push(sa.len());
            segs.push(Seg::Loop { body, count: (b - a) as u64, core, acc });
            prev = sb.clone();
        }
        if ok {
            match Code::build(&g, &prev, &outs) {
                Some(epi) => {
                    widths.push(prev.len());
                    segs.push(Seg::Straight(epi));
                }
                None => ok = false,
            }
        }
        if !ok {
            segs.clear();
            widths.clear();
            widths.push(n_in);
            segs.push(Seg::Straight(Code::build(&g, &inputs, &outs)?));
        }
        Some(Compiled { n_in, n_out, segs, widths })
    }

    pub fn n_in(&self) -> usize {
        self.n_in
    }

    /// Number of rerolled loops (diagnostics).
    pub fn loops(&self) -> usize {
        self.segs.iter().filter(|s| matches!(s, Seg::Loop { .. })).count()
    }

    /// Evaluate `pts` points: `inp` is pts x n_in, `out` is pts x n_out.
    pub fn eval_many(&self, inp: &[f64], out: &mut [f64], pts: usize) {
        let mut cur: Vec<f64> = inp[..pts * self.n_in].to_vec();
        for (seg, &_w) in self.segs.iter().zip(&self.widths) {
            match seg {
                Seg::Straight(code) => {
                    let mut next = vec![0.0; pts * code.outs.len()];
                    code.run_many(&cur, &mut next, pts);
                    cur = next;
                }
                Seg::Loop { body, count, core, acc } => {
                    run_loop(body, *count, core, acc, &mut cur, pts);
                }
            }
        }
        out[..pts * self.n_out].copy_from_slice(&cur[..pts * self.n_out]);
    }
}

/// Split loop slots into core state (compared for cycles) and accumulators
/// (v' = v + f(core), read by nothing else).
fn classify(g: &G, sa: &[u32], sa1: &[u32]) -> (Vec<usize>, Vec<usize>) {
    let d = sa.len();
    let all: Vec<usize> = (0..d).collect();
    // Duplicate ids in the state make slot identity ambiguous.
    let mut seen = HashMap::new();
    for &id in sa {
        if seen.insert(id, ()).is_some() {
            return (all, vec![]);
        }
    }
    let leaf: HashMap<u32, usize> = sa.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    // deps[node] = bitset of slots it reads (only for small d).
    if d > 64 {
        return (all, vec![]);
    }
    let mut memo: HashMap<u32, u64> = HashMap::new();
    fn deps(g: &G, id: u32, leaf: &HashMap<u32, usize>, memo: &mut HashMap<u32, u64>) -> u64 {
        let mut stack = vec![(id, false)];
        while let Some((n, done)) = stack.pop() {
            if memo.contains_key(&n) {
                continue;
            }
            if let Some(&s) = leaf.get(&n) {
                memo.insert(n, 1u64 << s);
                continue;
            }
            match g.e[n as usize] {
                E::Op(op, a, b, c) => {
                    let kids = [a, b, c];
                    if done {
                        let m = kids[..op.arity()].iter().fold(0u64, |m, k| m | memo[k]);
                        memo.insert(n, m);
                    } else {
                        stack.push((n, true));
                        for &k in &kids[..op.arity()] {
                            stack.push((k, false));
                        }
                    }
                }
                _ => {
                    memo.insert(n, 0);
                }
            }
        }
        memo[&id]
    }
    let dep: Vec<u64> = sa1.iter().map(|&r| deps(g, r, &leaf, &mut memo)).collect();
    fn is_inc(g: &G, id: u32, j: usize, leaf: &HashMap<u32, usize>, memo: &mut HashMap<u32, u64>, depth: u32) -> bool {
        if depth > 64 {
            return false;
        }
        if leaf.get(&id) == Some(&j) {
            return true;
        }
        let bit = 1u64 << j;
        match g.e[id as usize] {
            E::Op(Op::Add, a, b, _) => {
                (leaf.get(&a) == Some(&j) && deps(g, b, leaf, memo) & bit == 0) || (leaf.get(&b) == Some(&j) && deps(g, a, leaf, memo) & bit == 0)
            }
            E::Op(Op::Sub, a, b, _) => leaf.get(&a) == Some(&j) && deps(g, b, leaf, memo) & bit == 0,
            E::Op(Op::Sel, c, t, f) => {
                deps(g, c, leaf, memo) & bit == 0 && is_inc(g, t, j, leaf, memo, depth + 1) && is_inc(g, f, j, leaf, memo, depth + 1)
            }
            _ => false,
        }
    }
    let mut core = Vec::new();
    let mut acc = Vec::new();
    for j in 0..d {
        let read_by_others = (0..d).any(|i| i != j && dep[i] & (1u64 << j) != 0);
        if !read_by_others && sa1[j] != sa[j] && is_inc(g, sa1[j], j, &leaf, &mut memo, 0) {
            acc.push(j);
        } else {
            core.push(j);
        }
    }
    (core, acc)
}

#[derive(Clone, Copy)]
enum Phase {
    Empty,
    Search,
    /// No cycle can shorten the rest: run to the end.
    Plain,
    /// Cycle of period p detected at iteration i; capture at i+r and i+p.
    Capture { i: u64, p: u64, r: u64, q: u64 },
}

struct Lane {
    pt: usize,
    iter: u64,
    power: u64,
    lam: u64,
    phase: Phase,
    tort: [u64; MAX_CORE],
    acc_i: [f64; MAX_CORE],
    acc_r: [f64; MAX_CORE],
    saved: Vec<f64>,
}

/// Run `count` iterations of `body` on every point's state, in place.
fn run_loop(body: &Code, count: u64, core: &[usize], acc: &[usize], states: &mut [f64], pts: usize) {
    let d = body.n_in;
    if count == 0 || pts == 0 {
        return;
    }
    let detect = core.len() <= MAX_CORE && acc.len() <= MAX_CORE;
    let mut r = body.new_regs();
    let mut lanes: Vec<Lane> = (0..L)
        .map(|_| Lane { pt: 0, iter: 0, power: 1, lam: 1, phase: Phase::Empty, tort: [0; MAX_CORE], acc_i: [0.0; MAX_CORE], acc_r: [0.0; MAX_CORE], saved: vec![0.0; d] })
        .collect();
    let mut next = 0usize;
    let mut active = 0usize;
    let load = |r: &mut [f64], lane: &mut Lane, l: usize, pt: usize, states: &[f64]| {
        lane.pt = pt;
        lane.iter = 0;
        lane.power = 1;
        lane.lam = 1;
        lane.phase = if detect { Phase::Search } else { Phase::Plain };
        for s in 0..d {
            r[s * L + l] = states[pt * d + s];
        }
        for (c, &s) in core.iter().enumerate().take(MAX_CORE) {
            lane.tort[c] = states[pt * d + s].to_bits();
        }
    };
    for (l, lane) in lanes.iter_mut().enumerate() {
        if next < pts {
            load(&mut r, lane, l, next, states);
            next += 1;
            active += 1;
        }
    }
    let outs: Vec<usize> = body.outs.iter().map(|&o| o as usize).collect();
    while active > 0 {
        body.exec(&mut r);
        // New state into the input registers.
        for s in 0..d {
            let o = outs[s];
            if o != s {
                r.copy_within(o * L..o * L + L, s * L);
            }
        }
        for l in 0..L {
            let lane = &mut lanes[l];
            if matches!(lane.phase, Phase::Empty) {
                continue;
            }
            lane.iter += 1;
            let mut finished = lane.iter >= count;
            match lane.phase {
                Phase::Search => {
                    let same = core.iter().enumerate().all(|(c, &s)| r[s * L + l].to_bits() == lane.tort[c]);
                    if same {
                        let (i, p) = (lane.iter, lane.lam);
                        let remaining = count - i;
                        if remaining >= p && !finished {
                            let (q, rr) = (remaining / p, remaining % p);
                            for (c, &s) in acc.iter().enumerate() {
                                lane.acc_i[c] = r[s * L + l];
                            }
                            lane.phase = Phase::Capture { i, p, r: rr, q };
                            if rr == 0 {
                                for s in 0..d {
                                    lane.saved[s] = r[s * L + l];
                                }
                                for (c, &s) in acc.iter().enumerate() {
                                    lane.acc_r[c] = r[s * L + l];
                                }
                            }
                        } else {
                            lane.phase = Phase::Plain;
                        }
                    } else {
                        if lane.power == lane.lam {
                            for (c, &s) in core.iter().enumerate() {
                                lane.tort[c] = r[s * L + l].to_bits();
                            }
                            lane.power *= 2;
                            lane.lam = 0;
                        }
                        lane.lam += 1;
                    }
                }
                Phase::Capture { i, p, r: rr, q } => {
                    if lane.iter == i + rr {
                        for s in 0..d {
                            lane.saved[s] = r[s * L + l];
                        }
                        for (c, &s) in acc.iter().enumerate() {
                            lane.acc_r[c] = r[s * L + l];
                        }
                    }
                    if lane.iter == i + p {
                        for (c, &s) in acc.iter().enumerate() {
                            let cyc = r[s * L + l] - lane.acc_i[c];
                            lane.saved[s] = lane.acc_i[c] + q as f64 * cyc + (lane.acc_r[c] - lane.acc_i[c]);
                        }
                        let pt = lane.pt;
                        states[pt * d..pt * d + d].copy_from_slice(&lane.saved);
                        lane.phase = Phase::Empty;
                        active -= 1;
                        finished = false;
                        if next < pts {
                            load(&mut r, lane, l, next, states);
                            next += 1;
                            active += 1;
                        }
                    }
                }
                _ => {}
            }
            if finished {
                let pt = lane.pt;
                for s in 0..d {
                    states[pt * d + s] = r[s * L + l];
                }
                lane.phase = Phase::Empty;
                active -= 1;
                if next < pts {
                    load(&mut r, lane, l, next, states);
                    next += 1;
                    active += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ps::PsProgram;

    fn check(src: &str, n_in: usize, n_out: usize, inputs: &[Vec<f64>]) {
        let c = Compiled::compile(src.as_bytes(), n_in, n_out).expect("compile");
        let p = PsProgram::compile(src.as_bytes(), n_in, n_out).unwrap();
        let flat: Vec<f64> = inputs.iter().flatten().copied().collect();
        let mut out = vec![0.0; inputs.len() * n_out];
        c.eval_many(&flat, &mut out, inputs.len());
        for (k, inp) in inputs.iter().enumerate() {
            let mut o = vec![0.0; n_out];
            p.run(inp, &mut o);
            assert_eq!(&out[k * n_out..k * n_out + n_out], &o[..], "input {inp:?}");
        }
    }

    #[test]
    fn straight() {
        check("{ 2 copy mul 3 1 roll add }", 2, 2, &[vec![3.0, 4.0], vec![-1.5, 2.0]]);
        check("{ dup 0.5 gt { pop 1 } { pop 0 } ifelse }", 1, 1, &[vec![0.7], vec![0.2]]);
        check("{ 360 mul sin 2 div 0.5 add exch 4 mul cos abs }", 2, 2, &[vec![0.1, 0.3], vec![0.9, 0.01]]);
    }

    #[test]
    fn mandel_reroll() {
        // Unrolled Mandelbrot with varying spellings, like a generated program.
        let mut s = String::from("{ 0 0 0\n");
        let a = "2 copy dup mul exch dup mul add 4 lt { 2 copy mul 2 mul 3 1 roll dup mul exch dup mul exch sub 4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll } if\n";
        let b = "2 copy dup exch mul exch dup mul add 4 lt { 2 copy mul 2 mul 3 1 roll dup mul 2 -1 roll dup mul exch sub 4 index add exch 3 index add 3 2 roll 1 add 3 -2 roll } if\n";
        for i in 0..300 {
            s.push_str(if i % 3 == 0 { b } else { a });
        }
        s.push_str("pop pop 3 1 roll pop pop 300 div }");
        let c = Compiled::compile(s.as_bytes(), 2, 1).unwrap();
        assert_eq!(c.loops(), 1);
        let mut pts = Vec::new();
        for i in 0..40 {
            for j in 0..40 {
                pts.push(vec![-2.1 + 2.8 * i as f64 / 40.0, -1.4 + 2.8 * j as f64 / 40.0]);
            }
        }
        check(&s, 2, 1, &pts);
    }
}
