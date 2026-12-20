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

use crate::ps::{Node, OpCode, V};
mod code;
#[cfg(target_arch = "x86_64")]
mod narrow;
#[cfg(target_arch = "x86_64")]
mod jit;

pub use code::sin_deg;
use code::{Interp, Lin, Part, Range};
use std::cell::RefCell;

use crate::hash::HashMap;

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
    pub(super) fn commutative(self) -> bool {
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
        Sin => code::sin_deg(a, 0.0),
        Cos => code::sin_deg(a, 1.0),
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
    /// Constant: index into `G::consts` and whether it is a boolean.
    K(u32, bool),
    Op(Op, u32, u32, u32),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Num,
    Bool,
}

const MAX_NODES: usize = 8_000_000;
const OP_CACHE: usize = 8192; // power of two; ~160 KiB fits in L2 cache

struct G {
    e: Vec<E>,
    k: Vec<Kind>,
    consts: Vec<f64>,
    kmap: HashMap<(u64, bool), u32>,
    /// Fixed-size L2-resident hash-cons table for recent `E::Op` nodes.
    /// Avoids allocating/rehashing a 32 MiB HashMap on huge unrolled programs
    /// while preserving 100% of local/within-round CSE and canonicalization.
    opcache: Vec<(Op, u32, u32, u32, u32)>,
}

impl G {
    fn with_capacity(n: usize) -> G {
        let cap = n.min(MAX_NODES);
        G {
            e: Vec::with_capacity(cap),
            k: Vec::with_capacity(cap),
            consts: Vec::new(),
            kmap: HashMap::default(),
            opcache: vec![(Op::False, 0, 0, 0, u32::MAX); OP_CACHE],
        }
    }
    fn input(&mut self, idx: u32) -> Option<u32> {
        if self.e.len() >= MAX_NODES {
            return None;
        }
        let i = self.e.len() as u32;
        self.e.push(E::In(idx));
        self.k.push(Kind::Num);
        Some(i)
    }
    fn konst(&mut self, v: f64, k: Kind) -> Option<u32> {
        let key = (v.to_bits(), k == Kind::Bool);
        if let Some(&i) = self.kmap.get(&key) {
            return Some(i);
        }
        if self.e.len() >= MAX_NODES {
            return None;
        }
        let ci = self.consts.len() as u32;
        self.consts.push(v);
        let i = self.e.len() as u32;
        self.e.push(E::K(ci, key.1));
        self.k.push(k);
        self.kmap.insert(key, i);
        Some(i)
    }
    #[inline]
    fn node_op(&mut self, op: Op, a: u32, b: u32, c: u32, k: Kind) -> Option<u32> {
        let h = ((op as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (a as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
            ^ (b as u64).wrapping_mul(0x94D0_49BB_1331_11EB)
            ^ (c as u64).wrapping_mul(0x517C_C1B7_2722_0A95)) as usize;
        let slot = &mut self.opcache[h & (OP_CACHE - 1)];
        if slot.4 != u32::MAX && slot.0 == op && slot.1 == a && slot.2 == b && slot.3 == c {
            return Some(slot.4);
        }
        if self.e.len() >= MAX_NODES {
            return None;
        }
        let i = self.e.len() as u32;
        self.e.push(E::Op(op, a, b, c));
        self.k.push(k);
        *slot = (op, a, b, c, i);
        Some(i)
    }
    fn cval(&self, i: u32) -> Option<f64> {
        match self.e[i as usize] {
            E::K(ci, _) => Some(self.consts[ci as usize]),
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
        self.node_op(op, a, b, c, kind)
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

/// Structural hash of `id` as a function of the slots in `leaves`.
fn shape(g: &G, root: u32, leaves: &[u32], memo: &mut HashMap<u32, u64>, stack: &mut Vec<(u32, bool)>, budget: &mut usize) -> Option<u64> {
    stack.clear();
    stack.push((root, false));
    while let Some((id, done)) = stack.pop() {
        if memo.contains_key(&id) {
            continue;
        }
        if let Some(s) = leaves.iter().position(|&x| x == id) {
            memo.insert(id, mix(1, s as u64));
            continue;
        }
        match g.e[id as usize] {
            E::In(i) => {
                memo.insert(id, mix(2, i as u64));
            }
            E::K(ci, isb) => {
                memo.insert(id, mix(3, g.consts[ci as usize].to_bits() ^ (isb as u64) << 63));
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
                        if !memo.contains_key(&k) {
                            stack.push((k, false));
                        }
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
// Running it

/// Code that can run, for a block of points at a time.
struct Kernel {
    n_out: usize,
    /// Columns a block needs: inputs or outputs, whatever is more.
    width: usize,
    lanes: usize,
    code: Code,
}

enum Code {
    Any(Interp),
    #[cfg(target_arch = "x86_64")]
    Native(jit::Jit),
}

#[derive(Default)]
struct Scratch {
    st: Vec<f64>,
    col_a: Vec<f64>,
    col_b: Vec<f64>,
    last: Vec<f64>,
    old: Vec<f64>,
    rest: Vec<Rest>,
    room: Room,
}

/// What kernels need while they run.
#[derive(Default)]
struct Room {
    regs: Vec<[f64; code::LANES]>,
    #[cfg(target_arch = "x86_64")]
    spill: Vec<f64>,
    #[cfg(target_arch = "x86_64")]
    half: Vec<f32>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::default();
}

impl Kernel {
    /// `row`: constants each round takes from a table.
    fn new(l: &Lin, row: usize, native: bool) -> Kernel {
        let (n_out, width) = (l.outs.len(), l.n_in.max(l.outs.len()).max(1));
        #[cfg(target_arch = "x86_64")]
        if let Some(j) = native.then(|| jit::Jit::new(l, row, false)).flatten() {
            return Kernel { n_out, width, lanes: j.lanes(), code: Code::Native(j) };
        }
        let _ = (row, native);
        Kernel { n_out, width, lanes: code::LANES, code: Code::Any(Interp::new(l)) }
    }
    /// `rounds` times over a block, in place.
    fn run(&self, st: &mut [f64], rounds: usize, table: &[f64], room: &mut Room) {
        match &self.code {
            Code::Any(c) => c.run(st, rounds, table, &mut room.regs),
            #[cfg(target_arch = "x86_64")]
            Code::Native(c) => c.run(st, rounds, table, &mut room.spill),
        }
    }
}

/// Columns of values, one for each slot of the state.
struct Columns {
    pts: usize,
    v: Vec<f64>,
}

enum Seg {
    Straight(Vec<Stage>),
    Loop { body: Kernel, count: u64, core: Vec<usize>, acc: Vec<usize> },
}

/// A kernel with how often it runs on its own results, and its table.
struct Stage {
    kernel: Kernel,
    rounds: usize,
    table: Vec<f64>,
    #[cfg(target_arch = "x86_64")]
    half: Option<Half>,
}

/// The same in 32 bits, for points whose values are in `state`.
#[cfg(target_arch = "x86_64")]
struct Half {
    jit: jit::Jit,
    table: Vec<f32>,
    state: Vec<narrow::Whole>,
}

#[cfg(target_arch = "x86_64")]
impl Half {
    /// Rounds that make up for going to 32 bits and back.
    const ROUNDS: usize = 64;
    /// Rounds in 64 bits after which the values may be in `state`.
    const TRIES: usize = 8;

    fn new(body: &Lin, rounds: usize, table: &[f64]) -> Option<Half> {
        if rounds < Self::ROUNDS + Self::TRIES {
            return None;
        }
        let row = table.len() / rounds;
        let n = narrow::narrow(body, table, row)?;
        let jit = jit::Jit::new(&n.lin, row, true)?;
        Some(Half { jit, table: table.iter().map(|&v| v as f32).collect(), state: n.state })
    }

    /// Run on points `at` of the columns `v`, from round `from` on. Not if
    /// they have other values than this is for.
    fn run(&self, v: &mut [f64], pts: usize, at: std::ops::Range<usize>, from: usize, rounds: usize, room: &mut Room) -> bool {
        let w = self.jit.lanes();
        room.half.clear();
        for (c, is) in v.chunks_exact(pts).zip(&self.state) {
            let c = &c[at.clone()];
            if !c.iter().all(|&v| is.has(v)) {
                return false;
            }
            room.half.extend((0..w).map(|l| c[if l < c.len() { l } else { 0 }] as f32));
        }
        let row = self.table.len() / rounds;
        self.jit.run(&mut room.half, rounds - from, &self.table[from * row..], &mut room.spill);
        for (c, h) in v.chunks_exact_mut(pts).zip(room.half.chunks_exact(w)) {
            c[at.clone()].iter_mut().zip(h).for_each(|(c, &h)| *c = h as f64);
        }
        true
    }
}

impl Stage {
    fn new(p: &Part, native: bool) -> Stage {
        let (body, table, rounds) = match p {
            Part::Once(l) => (l, &[][..], 1),
            Part::Table { body, table, count } => (body, &table[..], *count),
        };
        Stage {
            kernel: Kernel::new(body, table.len() / rounds, native),
            rounds,
            table: table.to_vec(),
            #[cfg(target_arch = "x86_64")]
            half: native.then(|| Half::new(body, rounds, table)).flatten(),
        }
    }

    /// Rounds `rounds` for points `at` of the columns `from`, into `to`.
    fn run(&self, from: &[f64], to: &mut [f64], pts: usize, at: std::ops::Range<usize>, rounds: std::ops::Range<usize>, s: &mut Scratch) {
        let (k, lanes) = (&self.kernel, self.kernel.lanes);
        let row = self.table.len() / self.rounds;
        s.st.resize((k.width * lanes).max(s.st.len()), 0.0);
        let st = &mut s.st[..k.width * lanes];
        for first in at.clone().step_by(lanes) {
            let n = lanes.min(at.end - first);
            for (st, c) in st.chunks_exact_mut(lanes).zip(from.chunks_exact(pts)) {
                st[..n].copy_from_slice(&c[first..first + n]);
                // The rest of the block repeats a point: whatever there was
                // before could be slow to calculate with.
                let x = st[0];
                st[n..].fill(x);
            }
            k.run(st, rounds.len(), &self.table[rounds.start * row..], &mut s.room);
            for (st, c) in st.chunks_exact(lanes).zip(to.chunks_exact_mut(pts)) {
                c[first..first + n].copy_from_slice(&st[..n]);
            }
        }
    }

    /// All rounds for all points, transforming `cur` using `tmp` as scratch.
    fn run_all_in(&self, cur: &mut Vec<f64>, tmp: &mut Vec<f64>, pts: usize, s: &mut Scratch) {
        #[cfg(target_arch = "x86_64")]
        if let Some(h) = &self.half {
            let w = h.jit.lanes();
            let mut next_ready = false;
            for first in (0..pts).step_by(w) {
                let at = first..(first + w).min(pts);
                let fits = (0..Half::TRIES).any(|done| {
                    h.run(cur, pts, at.clone(), done, self.rounds, &mut s.room) || {
                        if !next_ready {
                            tmp.resize(cur.len(), 0.0);
                            next_ready = true;
                        }
                        self.run(cur, tmp, pts, at.clone(), done..done + 1, s);
                        cur.chunks_exact_mut(pts).zip(tmp.chunks_exact(pts)).for_each(|(v, n)| v[at.clone()].copy_from_slice(&n[at.clone()]));
                        false
                    }
                });
                if !fits {
                    if !next_ready {
                        tmp.resize(cur.len(), 0.0);
                        next_ready = true;
                    }
                    self.run(cur, tmp, pts, at.clone(), Half::TRIES..self.rounds, s);
                    cur.chunks_exact_mut(pts).zip(tmp.chunks_exact(pts)).for_each(|(v, n)| v[at.clone()].copy_from_slice(&n[at.clone()]));
                }
            }
            return;
        }
        tmp.resize(self.kernel.n_out * pts, 0.0);
        self.run(cur, tmp, pts, 0..pts, 0..self.rounds, s);
        std::mem::swap(cur, tmp);
    }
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
}

const MIN_RUN: usize = 16;
/// Conditionals in a round of a loop.
const MAX_STEPS: usize = 8;

impl Compiled {
    /// `domain` has the limits of each input.
    pub(crate) fn compile(body: &[Node], domain: &[(f64, f64)], n_out: usize) -> Option<Compiled> {
        static NATIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        Self::compile_for(body, domain, n_out, *NATIVE.get_or_init(|| std::env::var_os("CORPETI_NO_JIT").is_none()))
    }

    fn compile_for(body: &[Node], domain: &[(f64, f64)], n_out: usize, native: bool) -> Option<Compiled> {
        let n_in = domain.len();
        let mut g = G::with_capacity(body.len());
        let inputs: Vec<u32> = (0..n_in).map(|i| g.input(i as u32)).collect::<Option<_>>()?;
        let mut st = inputs.clone();
        let mut snaps: Vec<Vec<u32>> = Vec::new();
        sim(&mut g, body, &mut st, true, &mut snaps)?;
        // Outputs: the top n_out values (missing ones are 0).
        let mut outs = Vec::with_capacity(n_out);
        for j in 0..n_out {
            let idx = st.len() as isize - n_out as isize + j as isize;
            outs.push(if idx >= 0 { st[idx as usize] } else { g.konst(0.0, Kind::Num)? });
        }

        // Transition shapes between consecutive snapshots.
        use rayon::prelude::*;
        let shapes: Vec<Option<Vec<u64>>> = (0..snaps.len().saturating_sub(1))
            .into_par_iter()
            .with_min_len(32)
            .map_init(
                || (HashMap::<u32, u64>::default(), Vec::<(u32, bool)>::new()),
                |(memo, stack), k| {
                    let (a, b) = (&snaps[k], &snaps[k + 1]);
                    if a.len() != b.len() || a.is_empty() {
                        return None;
                    }
                    memo.clear();
                    let mut budget = 20_000usize;
                    b.iter().map(|&r| shape(&g, r, a, memo, stack, &mut budget)).collect()
                },
            )
            .collect();
        // Runs of rounds of the same transitions: from, to, transitions in a round.
        let mut runs: Vec<(usize, usize, usize)> = Vec::new();
        let mut k = 0;
        while k < shapes.len() {
            let len = |p: usize| (k..shapes.len().saturating_sub(p)).take_while(|&i| shapes[i].is_some() && shapes[i] == shapes[i + p]).count() + p;
            match (1..=MAX_STEPS).find_map(|p| Some((p, len(p) / p)).filter(|r| r.1 >= MIN_RUN)) {
                Some((p, n)) => {
                    runs.push((k, k + n * p, p));
                    k += n * p;
                }
                None => k += 1,
            }
        }

        // Straight code up to each loop, and after the last one.
        let straight = |from: &[u32], known: &[Range], to: &[u32]| -> Option<Seg> {
            let mut parts = Vec::new();
            code::split(Lin::build(&g, from, known, to)?, &mut parts);
            Some(Seg::Straight(parts.iter().map(|p| Stage::new(p, native)).collect()))
        };
        let known: Vec<Range> = domain.iter().map(|d| if d.0 <= d.1 { Range { lo: d.0, hi: d.1, int: false } } else { Range::ANY }).collect();
        let build = || -> Option<Vec<Seg>> {
            let mut segs = Vec::new();
            let (mut prev, mut at) = (&inputs, known.clone());
            for &(a, b, p) in &runs {
                let (sa, sa1) = (&snaps[a], &snaps[a + p]);
                segs.push(straight(prev, &at, sa)?);
                at = vec![Range::ANY; sa.len()];
                let body = Lin::build(&g, sa, &at, sa1)?;
                let (core, acc) = classify(&g, sa, sa1);
                segs.push(Seg::Loop { body: Kernel::new(&body, 0, native), count: ((b - a) / p) as u64, core, acc });
                prev = &snaps[b];
            }
            segs.push(straight(prev, &at, &outs)?);
            Some(segs)
        };
        let segs = match build() {
            Some(s) => s,
            None => vec![straight(&inputs, &known, &outs)?],
        };
        Some(Compiled { n_in, n_out, segs })
    }

    /// Number of loops found (diagnostics).
    pub fn loops(&self) -> usize {
        let tables = |s: &Seg| match s {
            Seg::Straight(k) => k.iter().filter(|k| k.rounds > 1).count(),
            Seg::Loop { .. } => 1,
        };
        self.segs.iter().map(tables).sum()
    }

    /// Evaluate `pts` points: `inp` is pts x n_in, `out` is pts x n_out.
    /// Inputs have to be within the domain.
    pub fn eval_many(&self, inp: &[f64], out: &mut [f64], pts: usize) {
        self.eval_many_inner(inp, None, None, out, pts);
    }

    /// Evaluate `pts` points, clamping inputs to `domain` and outputs to `range`
    /// without intermediate heap allocations.
    pub fn eval_many_clamped(&self, inp: &[f64], domain: &[(f64, f64)], range: &[(f64, f64)], out: &mut [f64], pts: usize) {
        self.eval_many_inner(inp, Some(domain), Some(range), out, pts);
    }

    fn eval_many_inner(&self, inp: &[f64], domain: Option<&[(f64, f64)]>, range: Option<&[(f64, f64)]>, out: &mut [f64], pts: usize) {
        if pts == 0 {
            return;
        }
        SCRATCH.with_borrow_mut(|s| {
            let mut col_a = std::mem::take(&mut s.col_a);
            let mut col_b = std::mem::take(&mut s.col_b);
            let ni = self.n_in;
            col_a.resize(ni * pts, 0.0);
            if ni == 2 {
                let (c0, c1) = col_a.split_at_mut(pts);
                match domain {
                    Some(dom) => {
                        let ((lo0, hi0), (lo1, hi1)) = (dom[0], dom[1]);
                        for (p, pair) in inp[..pts * 2].as_chunks::<2>().0.iter().enumerate() {
                            let (x, y) = (pair[0], pair[1]);
                            c0[p] = if x >= lo0 { x.min(hi0) } else { lo0 };
                            c1[p] = if y >= lo1 { y.min(hi1) } else { lo1 };
                        }
                    }
                    None => {
                        for (p, pair) in inp[..pts * 2].as_chunks::<2>().0.iter().enumerate() {
                            c0[p] = pair[0];
                            c1[p] = pair[1];
                        }
                    }
                }
            } else {
                for p in 0..pts {
                    let row = &inp[p * ni..p * ni + ni];
                    for i in 0..ni {
                        let v = row[i];
                        col_a[i * pts + p] = match domain {
                            Some(dom) => if v >= dom[i].0 { v.min(dom[i].1) } else { dom[i].0 },
                            None => v,
                        };
                    }
                }
            }
            for seg in &self.segs {
                match seg {
                    Seg::Straight(stages) => {
                        for st in stages {
                            st.run_all_in(&mut col_a, &mut col_b, pts, s);
                        }
                    }
                    Seg::Loop { body, count, core, acc } => {
                        let mut cur = Columns { pts, v: col_a };
                        run_loop(body, *count, core, acc, &mut cur, s);
                        col_a = cur.v;
                    }
                }
            }
            let no = self.n_out;
            if no > 0 {
                match range {
                    Some(rng) => {
                        for (p, o) in out.chunks_exact_mut(no).take(pts).enumerate() {
                            for j in 0..no {
                                o[j] = col_a[j * pts + p].clamp(rng[j].0, rng[j].1);
                            }
                        }
                    }
                    None => {
                        for (p, o) in out.chunks_exact_mut(no).take(pts).enumerate() {
                            for j in 0..no {
                                o[j] = col_a[j * pts + p];
                            }
                        }
                    }
                }
            }
            s.col_a = col_a;
            s.col_b = col_b;
        });
    }
}

/// Pick rounds between looks at the state. Preferring a divisor of `count`
/// near 16..24 avoids dumping fixed-point pixels into a second `rest` pass
/// while amortizing JIT exit/check overhead.
fn pick_look(count: u64) -> u64 {
    [20, 16, 24, 25, 15, 14, 12, 10, 8].into_iter().find(|&k| count % k == 0).unwrap_or(16)
}

/// What is left to do of a point: some rounds, and then so much to add to
/// its accumulators.
struct Rest {
    pt: usize,
    rounds: u64,
}

/// Run `count` rounds of `body` on every point, in place. `core` are the
/// slots that decide what comes next, `acc` those that only add up.
fn run_loop(body: &Kernel, count: u64, core: &[usize], acc: &[usize], cur: &mut Columns, s: &mut Scratch) {
    let (w, d, pts) = (body.lanes, body.n_out, cur.pts);
    assert!(w <= 64 && w % 8 == 0);
    s.st.resize((body.width * w).max(s.st.len()), 0.0);
    let st = &mut s.st[..body.width * w];
    s.rest.clear();
    let rest = &mut s.rest;
    // State at the last look, and at an older one that moves on at ages
    // that double.
    s.last.resize((d * w).max(s.last.len()), 0.0);
    s.old.resize((d * w).max(s.old.len()), 0.0);
    let last = &mut s.last[..d * w];
    let old = &mut s.old[..d * w];
    const NOBODY: usize = usize::MAX;
    let mut who = [NOBODY; 64];
    let (mut old_at, mut renew, mut born) = ([0u64; 64], [0u64; 64], [0u64; 64]);
    let (mut next, mut active) = (0, 0);
    let acc_mask: u64 = if d <= 64 { acc.iter().fold(0u64, |m, &k| m | (1u64 << k)) } else { 0 };
    let is_acc = |k: usize| if d <= 64 { (acc_mask >> k) & 1 != 0 } else { acc.contains(&k) };
    // Looks so far, and the first at which something is due: a point that
    // has few rounds left, or an old state to renew.
    let mut due = 0;
    let mut now = 0u64;
    let look = pick_look(count);
    let look_n = look as usize;
    // Put the next point in a lane; age counts from here.
    macro_rules! fill {
        ($l:expr) => {{
            let l = $l;
            if next < pts && count > look {
                for k in 0..d {
                    let v = cur.v[k * pts + next];
                    st[k * w + l] = v;
                    last[k * w + l] = v;
                    old[k * w + l] = v;
                }
                (who[l], old_at[l], renew[l], born[l]) = (next, 0, 1, now);
                due = due.min(now + 1);
                next += 1;
                active += 1;
            } else {
                who[l] = NOBODY;
            }
        }};
    }
    if count <= look {
        rest.extend((0..pts).map(|pt| Rest { pt, rounds: count }));
        next = pts;
    }
    for l in 0..w {
        fill!(l);
    }
    if active < w && active > 0 {
        // Idle lanes do the same as the first.
        for k in 0..d {
            let v = st[k * w];
            (0..w).filter(|&l| who[l] == NOBODY).for_each(|l| st[k * w + l] = v);
        }
    }
    while active > 0 {
        body.run(st, look_n, &[], &mut s.room);
        now += 1;
        let (ma, mb) = alike2(st, last, old, core, w);
        let mut m = ma | mb;
        while m != 0 {
            let l = m.trailing_zeros() as usize;
            m &= m - 1;
            if who[l] == NOBODY {
                continue;
            }
            let at = (now - born[l]) * look;
            // Looks since the state it equals.
            let (than, period) = if (ma >> l) & 1 != 0 { (&*last, look) } else { (&*old, at - old_at[l] * look) };
            let left = count - at;
            let (times, rounds) = (left / period, left % period);
            for k in 0..d {
                let v = st[k * w + l];
                cur.v[k * pts + who[l]] = if is_acc(k) && times > 0 { v + times as f64 * (v - than[k * w + l]) } else { v };
            }
            if rounds > 0 {
                rest.push(Rest { pt: who[l], rounds });
            }
            active -= 1;
            fill!(l);
        }
        // Keep tracked slots (core + acc) as the last state.
        for &k in core.iter().chain(acc) {
            let off = k * w;
            last[off..off + w].copy_from_slice(&st[off..off + w]);
        }
        if now >= due {
            due = u64::MAX;
            for l in 0..w {
                if who[l] == NOBODY {
                    continue;
                }
                let age = now - born[l];
                if count - age * look <= look {
                    for k in 0..d {
                        cur.v[k * pts + who[l]] = st[k * w + l];
                    }
                    if count > age * look {
                        rest.push(Rest { pt: who[l], rounds: count - age * look });
                    }
                    active -= 1;
                    fill!(l);
                    if who[l] != NOBODY {
                        due = due.min(now + 1);
                    }
                    continue;
                }
                if age >= renew[l] {
                    for &k in core.iter().chain(acc) {
                        old[k * w + l] = st[k * w + l];
                    }
                    old_at[l] = age;
                    renew[l] = age * 2;
                }
                // When only the last rounds are left.
                due = due.min(born[l] + renew[l].min((count - 1) / look));
            }
        }
    }
    // The rounds left, those with a similar number together.
    rest.sort_unstable_by_key(|r| std::cmp::Reverse(r.rounds));
    for block in rest.chunks(w) {
        for l in 0..w {
            let r = block.get(l).unwrap_or(&block[0]);
            for k in 0..d {
                st[k * w + l] = cur.v[k * pts + r.pt];
            }
        }
        let (mut n, mut at) = (block.len(), 0);
        while n > 0 {
            let step = block[n - 1].rounds - at;
            if step > 0 {
                body.run(st, step as usize, &[], &mut s.room);
                at += step;
            }
            while n > 0 && block[n - 1].rounds == at {
                n -= 1;
                for k in 0..d {
                    cur.v[k * pts + block[n].pt] = st[k * w + n];
                }
            }
        }
    }
}

/// The lanes (up to 64, multiple of 8) in which all slots of `core` have the
/// exact same bits as `y` and `z`, respectively.
#[inline]
fn alike2(x: &[f64], y: &[f64], z: &[f64], core: &[usize], w: usize) -> (u64, u64) {
    #[cfg(target_arch = "x86_64")]
    {
        static HAS_AVX512F: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *HAS_AVX512F.get_or_init(|| std::arch::is_x86_feature_detected!("avx512f")) {
            // SAFETY: avx512f checked, w <= 64 and w % 8 == 0, slices indexed within core * w + w.
            return unsafe { alike2_avx512(x, y, z, core, w) };
        }
    }
    alike2_scalar(x, y, z, core, w)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn alike2_avx512(x: &[f64], y: &[f64], z: &[f64], core: &[usize], w: usize) -> (u64, u64) {
    use std::arch::x86_64::*;
    let mut ma = if w == 64 { !0u64 } else { (1u64 << w) - 1 };
    let mut mb = ma;
    for &k in core {
        let off = k * w;
        let (mut ta, mut tb) = (0u64, 0u64);
        let mut i = 0;
        while i < w {
            let vx = _mm512_loadu_si512(x.as_ptr().add(off + i).cast());
            let vy = _mm512_loadu_si512(y.as_ptr().add(off + i).cast());
            let vz = _mm512_loadu_si512(z.as_ptr().add(off + i).cast());
            ta |= (_mm512_cmpeq_epi64_mask(vx, vy) as u64) << i;
            tb |= (_mm512_cmpeq_epi64_mask(vx, vz) as u64) << i;
            i += 8;
        }
        ma &= ta;
        mb &= tb;
        if (ma | mb) == 0 {
            break;
        }
    }
    (ma, mb)
}

fn alike2_scalar(x: &[f64], y: &[f64], z: &[f64], core: &[usize], w: usize) -> (u64, u64) {
    let mut ma = if w == 64 { !0u64 } else { (1u64 << w) - 1 };
    let mut mb = ma;
    for &k in core {
        let (xk, yk, zk) = (&x[k * w..][..w], &y[k * w..][..w], &z[k * w..][..w]);
        let (mut ta, mut tb) = (0u64, 0u64);
        for (i, ((xc, yc), zc)) in xk.as_chunks::<8>().0.iter().zip(yk.as_chunks::<8>().0).zip(zk.as_chunks::<8>().0).enumerate() {
            let eqa: [u8; 8] = std::array::from_fn(|j| (xc[j].to_bits() == yc[j].to_bits()) as u8);
            let eqb: [u8; 8] = std::array::from_fn(|j| (xc[j].to_bits() == zc[j].to_bits()) as u8);
            let ba = u64::from_le_bytes(eqa).wrapping_mul(0x0102_0408_1020_4080) >> 56;
            let bb = u64::from_le_bytes(eqb).wrapping_mul(0x0102_0408_1020_4080) >> 56;
            ta |= ba << (i * 8);
            tb |= bb << (i * 8);
        }
        ma &= ta;
        mb &= tb;
        if (ma | mb) == 0 {
            break;
        }
    }
    (ma, mb)
}

/// Split loop slots into core state (compared for cycles) and accumulators
/// (v' = v + f(core), read by nothing else).
fn classify(g: &G, sa: &[u32], sa1: &[u32]) -> (Vec<usize>, Vec<usize>) {
    let d = sa.len();
    let all: Vec<usize> = (0..d).collect();
    // Duplicate ids in the state make slot identity ambiguous.
    let mut seen: HashMap<_, _> = HashMap::default();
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
    let mut memo: HashMap<u32, u64> = HashMap::default();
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
        if sa1[j] == sa[j] {
            continue; // it stays as it is
        }
        if !read_by_others && is_inc(g, sa1[j], j, &leaf, &mut memo, 0) {
            acc.push(j);
        } else {
            core.push(j);
        }
    }
    (core, acc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ps::{parse, PsProgram};

    fn check(src: &str, n_in: usize, n_out: usize, inputs: &[Vec<f64>]) {
        let reach = |i: usize| inputs.iter().fold((f64::MAX, f64::MIN), |r, p| (r.0.min(p[i]), r.1.max(p[i])));
        let domain: Vec<_> = (0..n_in).map(reach).collect();
        for native in [false, true] {
            check_for(src, &domain, n_out, inputs, native);
        }
    }

    fn check_for(src: &str, domain: &[(f64, f64)], n_out: usize, inputs: &[Vec<f64>], native: bool) {
        let n_in = domain.len();
        let c = Compiled::compile_for(&parse(src.as_bytes()).unwrap(), domain, n_out, native).expect("compile");
        let p = PsProgram::compile(src.as_bytes(), n_in, n_out).unwrap();
        let flat: Vec<f64> = inputs.iter().flatten().copied().collect();
        let mut out = vec![0.0; inputs.len() * n_out];
        c.eval_many(&flat, &mut out, inputs.len());
        for (k, inp) in inputs.iter().enumerate() {
            let mut o = vec![0.0; n_out];
            p.run(inp, &mut o);
            assert_eq!(&out[k * n_out..k * n_out + n_out], &o[..], "input {inp:?}, native {native}: {src:.300}");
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
        let c = Compiled::compile(&parse(s.as_bytes()).unwrap(), &[(-2.1, 0.7), (-1.4, 1.4)], 1).unwrap();
        assert_eq!(c.loops(), 1);
        let mut pts = Vec::new();
        for i in 0..40 {
            for j in 0..40 {
                pts.push(vec![-2.1 + 2.8 * i as f64 / 40.0, -1.4 + 2.8 * j as f64 / 40.0]);
            }
        }
        check(&s, 2, 1, &pts);
    }

    /// Points all over `lo..hi`.
    fn spread(n: usize, dims: usize, lo: f64, hi: f64) -> Vec<Vec<f64>> {
        let mut seed = 11u64;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            lo + (hi - lo) * (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        (0..n).map(|_| (0..dims).map(|_| rnd()).collect()).collect()
    }

    fn loops(src: &str, domain: &[(f64, f64)]) -> usize {
        Compiled::compile(&parse(src.as_bytes()).unwrap(), domain, 1).unwrap().loops()
    }

    /// Two conditionals in each round, with a sine in one.
    #[test]
    fn rounds_of_several_steps() {
        let step = "2 copy dup mul exch dup mul add 4 lt { 2 copy mul 2 mul 3 1 roll dup mul exch dup mul exch sub 4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll } if\n";
        let trap = "2 copy 16000 mul sin exch 16000 mul sin mul 0.85 gt {exch pop 100 exch} if\n";
        let s = format!("{{ 0 0 0 {} {} pop pop 3 1 roll pop pop }}", step.repeat(40), (step.to_string() + trap).repeat(700));
        assert_eq!(loops(&s, &[(-0.8, 0.4), (-0.6, 0.6)]), 2);
        check(&s, 2, 1, &spread(700, 2, -0.6, 0.4));
    }

    /// Other constants in each round: whole numbers, and not.
    #[test]
    fn rounds_with_their_own_constants() {
        for (round, n) in [("dup dup mul KEY add 3 -1 roll add 4093 mod\n", 2), ("dup mul KEY 4093 div add 1.75 sub\n", 1), ("exch KEY mul 911 idiv 2 index sub 777 mod exch 1 index add -50 mod\n", 3)] {
            let mut s = String::from("{ cvi exch cvi exch ");
            (0..500u64).for_each(|i| s += &round.replace("KEY", &(i * 7919 % 4093).to_string()));
            s += "}";
            let inputs = spread(150, 3, 0.0, 900.0);
            assert_eq!(loops(&s, &[(0.0, 900.0); 3]), 1, "{round}");
            check(&s, 3, n, &inputs);
            // A loop that forgets a cycle: nothing in it may be cut short.
            check(&s, 3, n, &inputs[..1]);
        }
    }

    /// Small whole numbers are calculated in 32 bits; what does not fit
    /// there is not, be it from the start or only at first.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn rounds_of_small_whole_numbers() {
        if !std::arch::is_x86_feature_detected!("avx512f") {
            return;
        }
        let rounds = [
            ("dup dup mul KEY add 3 -1 roll add 4093 mod", true),
            ("dup dup mul KEY add 3 -1 roll add 4095 mod", true),
            ("dup dup mul KEY add 3 -1 roll add 5000 mod", false),
            ("exch KEY mul 1 index add 911 mod exch dup 300 gt { 300 sub } { 5 add } ifelse", false),
            ("KEY 2 index sub abs 3 1 roll 2 copy lt { exch } if 3 -1 roll mul 1021 mod", true),
            ("KEY sub 61 mul neg abs 777 mod exch 2 index add 99 idiv exch", true),
            ("KEY 2 index sub 777 mod 3 1 roll add -7 mod", false),
            ("KEY 0.5 add add 777 cvi exch cvi exch mod", false),
        ];
        let mut wrong = Vec::new();
        for (round, half) in rounds {
            let mut s = String::from("{ cvi exch cvi exch ");
            (0..300u64).for_each(|i| s += &format!("{round}\n").replace("KEY", &(i * 7919 % 4093).to_string()));
            s += "}";
            for (lo, hi) in [(0.0, 900.0), (-3.0, 40000.0)] {
                let c = Compiled::compile_for(&parse(s.as_bytes()).unwrap(), &[(lo, hi); 3], 2, true).unwrap();
                let is = c.segs.iter().any(|s| matches!(s, Seg::Straight(k) if k.iter().any(|k| k.half.is_some())));
                wrong.extend((is != half).then_some(round));
                let mut inputs = spread(500, 3, lo, hi);
                check(&s, 3, 3, &inputs);
                inputs[0] = vec![-0.0, -0.4, 0.0];
                check(&s, 3, 3, &inputs[..1]);
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    #[test]
    fn divisions_of_any_sign() {
        let mut pts = spread(300, 2, -40.0, 40.0);
        pts.extend(spread(300, 2, -2.0e9, 2.0e9));
        pts.extend([vec![0.0, 0.0], vec![7.0, 0.0], vec![-7.0, 0.9], vec![6.0, -3.0]]);
        check("{ cvi exch cvi exch 2 copy idiv 3 1 roll mod }", 2, 2, &pts);
        for m in [1.0, -1.0, 3.0, -7.0, 10.0, 4093.0, -65536.0, 2147483647.0, 0.0] {
            check(&format!("{{ cvi exch cvi dup {m} cvi mod exch {m} cvi idiv }}"), 2, 2, &pts);
        }
    }

    #[test]
    fn sines_are_right() {
        let mut worst = 0f64;
        for p in spread(20000, 1, -20000.0, 20000.0) {
            let a = p[0];
            let r = (a % 360.0).to_radians();
            worst = worst.max((sin_deg(a, 0.0) - r.sin()).abs()).max((sin_deg(a, 1.0) - r.cos()).abs());
        }
        assert!(worst < 2e-15, "{worst}");
        for (a, s) in [(0.0, 0.0), (90.0, 1.0), (180.0, 0.0), (270.0, -1.0), (-90.0, -1.0), (720.0, 0.0)] {
            assert_eq!(sin_deg(a, 0.0), s, "{a}");
        }
    }

    /// Programs put together at random give what running them step by step
    /// does.
    #[test]
    fn any_program() {
        let mut seed = 3u64;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let one = ["neg", "abs", "floor", "ceiling", "round", "truncate", "sin", "cos", "abs sqrt", "cvi", "0.37 mul", "3 add", "8 div", "dup mul 50 div", "cvi 12 mod", "cvi 5 idiv", "abs 1 add ln"];
        let two = ["add", "sub", "mul 40 div", "div", "cvi exch cvi mod", "cvi exch cvi idiv", "2 copy gt { exch } if pop", "lt { 3 } { -4.5 } ifelse", "2 copy eq 3 1 roll le or { 1 } { 2 } ifelse", "2 copy lt 3 1 roll ne and not { 7 } { 0.25 } ifelse"];
        for case in 0..400 {
            let mut s = String::from("{ ");
            for _ in 0..1 + rnd(40) {
                match rnd(3) {
                    0 => s += ["exch ", "3 1 roll ", "3 -1 roll "][rnd(3)],
                    1 => {
                        s += "1 index ";
                        s += two[rnd(two.len())];
                        s += " ";
                    }
                    _ => {
                        s += one[rnd(one.len())];
                        s += " ";
                    }
                }
            }
            s += "}";
            check(&s, 3, 3, &spread(70 + case % 3, 3, -90.0, 90.0));
        }
    }

    /// More values at once than there are registers.
    #[test]
    fn many_values() {
        for n in [5, 9, 14, 20, 29, 31, 45, 70] {
            let mut s = String::from("{ ");
            (0..n).for_each(|i| s += &format!("{} index {} add dup sin mul ", i % 3, i));
            (0..n).for_each(|i| s += &format!("{} index mul 3 1 roll exch 2 copy lt {{ exch }} if {i} sub 3 1 roll add {n} div ", n / 2 - i / 2));
            s += "}";
            check(&s, 3, 3, &spread(100, 3, -5.0, 5.0));
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx512f") {
                let c = Compiled::compile_for(&parse(s.as_bytes()).unwrap(), &[(-5.0, 5.0); 3], 3, true).unwrap();
                assert!(c.segs.iter().all(|s| matches!(s, Seg::Straight(k) if k.iter().all(|k| matches!(k.kernel.code, Code::Native(_))))));
            }
        }
    }
}
