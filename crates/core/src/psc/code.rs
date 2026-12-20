//! Linear code for expression graphs: lowered to operations that exist for
//! whole vectors, with the loops hidden in unrolled code found again, and a
//! portable interpreter that runs each operation over a block of points.

use super::{ap, Kind, Op, E, G};
use super::HashMap;

/// What the machine does. Truths only exist between these: a value that
/// enters or leaves code is a number.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum P {
    Add,
    Sub,
    Mul,
    Div,
    Max,
    /// a * b + c, rounded once.
    Fma,
    /// c - a * b, rounded once.
    Fnma,
    Sqrt,
    Abs,
    Neg,
    Floor,
    Ceil,
    Trunc,
    /// To the nearest, halves to even.
    Even,
    Lt,
    Le,
    Eq,
    Ne,
    And,
    Or,
    Xor,
    Not,
    /// If a then b else c.
    Sel,
    /// One point at a time.
    Call(Op),
}

impl P {
    pub fn arity(self) -> usize {
        use P::*;
        match self {
            Sqrt | Abs | Neg | Floor | Ceil | Trunc | Even | Not => 1,
            Fma | Fnma | Sel => 3,
            Call(op) => op.arity(),
            _ => 2,
        }
    }
    /// Whether the result is a truth.
    pub fn truth(self) -> bool {
        use P::*;
        matches!(self, Lt | Le | Eq | Ne | And | Or | Xor | Not)
    }
}

/// An operand: a value (inputs first, then the result of each operation),
/// or an index into the constants, or into this round's row of the table.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum A {
    V(u32),
    C(u32),
    T(u32),
}
const Z: A = A::C(u32::MAX);

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct I {
    pub p: P,
    pub a: [A; 3],
}

impl I {
    pub fn args(&self) -> &[A] {
        &self.a[..self.p.arity()]
    }
}

#[derive(Debug, Default, Clone)]
pub struct Lin {
    pub n_in: usize,
    pub consts: Vec<f64>,
    pub ins: Vec<I>,
    pub outs: Vec<A>,
}

/// What is known of a value. With finite ends it is never NaN.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub lo: f64,
    pub hi: f64,
    /// It has no fraction.
    pub int: bool,
}

impl Range {
    pub const ANY: Range = Range { lo: f64::NEG_INFINITY, hi: f64::INFINITY, int: false };
    fn mag(&self) -> f64 {
        self.lo.abs().max(self.hi.abs())
    }
    /// Sums and products of whole numbers below this are exact.
    fn exact(&self) -> bool {
        self.int && self.mag() < 9007199254740992.0
    }
}

struct Lower {
    out: Lin,
    ranges: Vec<Range>,
    known: HashMap<u64, u32>,
}

impl Lower {
    fn k(&mut self, v: f64) -> A {
        let n = self.out.consts.len() as u32;
        let i = *self.known.entry(v.to_bits()).or_insert(n);
        if i == n {
            self.out.consts.push(v);
        }
        A::C(i)
    }
    fn cval(&self, a: A) -> Option<f64> {
        match a {
            A::C(i) => Some(self.out.consts[i as usize]),
            _ => None,
        }
    }
    fn range(&self, a: A) -> Range {
        match a {
            A::V(i) => self.ranges[i as usize],
            A::C(i) => {
                let v = self.out.consts[i as usize];
                Range { lo: v, hi: v, int: v.trunc() == v }
            }
            A::T(_) => Range::ANY,
        }
    }
    fn emit(&mut self, p: P, a: &[A]) -> A {
        let mut args = [Z; 3];
        args[..a.len()].copy_from_slice(a);
        if matches!(p, P::Add | P::Mul | P::Eq | P::Ne) && matches!(args[0], A::C(_)) {
            args.swap(0, 1);
        }
        let r = self.range_of(p, &args);
        self.out.ins.push(I { p, a: args });
        self.ranges.push(r);
        A::V((self.out.n_in + self.out.ins.len() - 1) as u32)
    }
    fn range_of(&self, p: P, a: &[A; 3]) -> Range {
        let r = |i: usize| self.range(a[i]);
        let hull2 = |lo: f64, hi: f64, int: bool| {
            if lo.is_finite() && hi.is_finite() {
                let r = Range { lo, hi, int };
                Range { int: r.exact(), ..r }
            } else {
                Range::ANY
            }
        };
        let mul_range = |x: Range, y: Range| {
            let p0 = x.lo * y.lo;
            let p1 = x.lo * y.hi;
            let p2 = x.hi * y.lo;
            let p3 = x.hi * y.hi;
            if p0.is_nan() || p1.is_nan() || p2.is_nan() || p3.is_nan() {
                return Range::ANY;
            }
            let lo = p0.min(p1).min(p2).min(p3);
            let hi = p0.max(p1).max(p2).max(p3);
            hull2(lo, hi, x.int && y.int)
        };
        match p {
            P::Add => {
                let (x, y) = (r(0), r(1));
                hull2(x.lo + y.lo, x.hi + y.hi, x.int && y.int)
            }
            P::Sub => {
                let (x, y) = (r(0), r(1));
                hull2(x.lo - y.hi, x.hi - y.lo, x.int && y.int)
            }
            P::Mul => mul_range(r(0), r(1)),
            P::Fma => {
                let m = mul_range(r(0), r(1));
                let z = r(2);
                hull2(m.lo + z.lo, m.hi + z.hi, m.int && z.int)
            }
            P::Sqrt => {
                let x = r(0);
                if x.lo >= 0.0 {
                    hull2(0.0, x.hi.sqrt(), false)
                } else {
                    Range::ANY
                }
            }
            P::Max => {
                let (x, y) = (r(0), r(1));
                hull2(x.lo.max(y.lo), x.hi.max(y.hi), x.int && y.int)
            }
            P::Abs => {
                let x = r(0);
                let lo = if x.lo <= 0.0 && x.hi >= 0.0 { 0.0 } else { x.lo.abs().min(x.hi.abs()) };
                hull2(lo, x.mag(), x.int)
            }
            P::Neg => {
                let x = r(0);
                hull2(-x.hi, -x.lo, x.int)
            }
            P::Floor => {
                let x = r(0);
                hull2(x.lo.floor(), x.hi.floor(), true)
            }
            P::Ceil => {
                let x = r(0);
                hull2(x.lo.ceil(), x.hi.ceil(), true)
            }
            P::Trunc => {
                let x = r(0);
                hull2(x.lo.trunc(), x.hi.trunc(), true)
            }
            P::Even => {
                let x = r(0);
                hull2(x.lo.round_ties_even(), x.hi.round_ties_even(), true)
            }
            P::Sel => {
                let (x, y) = (r(1), r(2));
                hull2(x.lo.min(y.lo), x.hi.max(y.hi), x.int && y.int)
            }
            _ => Range::ANY,
        }
    }
    fn limit(&mut self, a: A, r: Range) -> A {
        if let A::V(i) = a {
            self.ranges[i as usize] = r;
        }
        a
    }
    /// The multiplication that gave `a`.
    fn product(&self, a: A) -> Option<[A; 2]> {
        let A::V(i) = a else { return None };
        let i = self.out.ins.get((i as usize).checked_sub(self.out.n_in)?)?;
        (i.p == P::Mul && self.range(a).exact()).then_some([i.a[0], i.a[1]])
    }
    fn add(&mut self, a: A, b: A) -> A {
        // With whole numbers it makes no difference when it is rounded.
        if self.range_of(P::Add, &[a, b, Z]).exact() {
            for (m, s) in [(a, b), (b, a)] {
                if let Some([x, y]) = self.product(m) {
                    return self.emit(P::Fma, &[x, y, s]);
                }
            }
        }
        self.emit(P::Add, &[a, b])
    }
    fn trunc(&mut self, a: A) -> A {
        match self.cval(a) {
            Some(v) => self.k(v.trunc()),
            None if self.range(a).int => a,
            None => self.emit(P::Trunc, &[a]),
        }
    }
    /// Quotient without its fraction, and remainder if asked for.
    fn divide(&mut self, a: A, b: A, rest: bool) -> A {
        let (a, b) = (self.trunc(a), self.trunc(b));
        let (ra, rb) = (self.range(a), self.range(b));
        let zero = self.k(0.0);
        let q = match self.cval(b) {
            Some(0.0) => return zero,
            Some(m) if rest && ra.mag() < m.abs() => return a,
            Some(m) if ra.mag() < 2f64.powi(51) && m.abs() < 2f64.powi(51) => {
                // The inverse, a little too large: less than what separates
                // a quotient from the next whole number.
                let inv = (1.0 / m.abs()).next_up().copysign(m);
                let inv = self.k(inv);
                let t = self.emit(P::Mul, &[a, inv]);
                self.emit(P::Trunc, &[t])
            }
            _ => {
                let t = self.emit(P::Div, &[a, b]);
                self.emit(P::Trunc, &[t])
            }
        };
        let mut v = q;
        if rest {
            v = self.emit(P::Fnma, &[q, b, a]);
            if rb.mag().is_finite() {
                let m = rb.mag() - 1.0;
                let r = Range { lo: if ra.lo >= 0.0 { 0.0 } else { -m }, hi: if ra.hi <= 0.0 { 0.0 } else { m }, int: true };
                self.limit(v, r);
            }
        }
        if rb.lo > 0.0 || rb.hi < 0.0 {
            return v;
        }
        let none = self.emit(P::Eq, &[b, zero]);
        self.emit(P::Sel, &[none, zero, v])
    }
    fn truth(&mut self, p: P, a: A, b: A) -> A {
        let (a, b) = if self.cval(a).is_some() { (b, a) } else { (a, b) };
        match (p, self.cval(b).map(|v| v != 0.0)) {
            (P::And, Some(true)) | (P::Or | P::Xor, Some(false)) => a,
            (P::And, Some(false)) | (P::Or, Some(true)) => b,
            (P::Xor, Some(true)) => self.not(a),
            _ => self.emit(p, &[a, b]),
        }
    }
    fn not(&mut self, a: A) -> A {
        match self.cval(a) {
            Some(v) => self.k((v == 0.0) as u8 as f64),
            None => self.emit(P::Not, &[a]),
        }
    }
    /// As [`sin_deg`], `turn` quarters of a circle ahead.
    fn sin(&mut self, a: A, turn: f64) -> A {
        let (inv, n90) = (self.k(1.0 / 90.0), self.k(90.0));
        let q = self.emit(P::Mul, &[a, inv]);
        let q = self.emit(P::Even, &[q]);
        let r = self.emit(P::Fnma, &[q, n90, a]);
        let k = self.k(RADIAN);
        let x = self.emit(P::Mul, &[r, k]);
        let z = self.emit(P::Mul, &[x, x]);
        let mut poly = |c: &[f64]| {
            let mut v = self.k(c[0]);
            for &c in &c[1..] {
                let c = self.k(c);
                v = self.emit(P::Fma, &[v, z, c]);
            }
            v
        };
        let (s, c) = (poly(&SIN), poly(&COS));
        let xz = self.emit(P::Mul, &[x, z]);
        let s = self.emit(P::Fma, &[xz, s, x]);
        let one = self.k(1.0);
        let c = self.emit(P::Fma, &[z, c, one]);
        let n = if turn != 0.0 {
            let t = self.k(turn);
            self.emit(P::Add, &[q, t])
        } else {
            q
        };
        let (quarter, four, half, two, zero) = (self.k(0.25), self.k(4.0), self.k(0.5), self.k(2.0), self.k(0.0));
        let f = self.emit(P::Mul, &[n, quarter]);
        let f = self.emit(P::Floor, &[f]);
        let n = self.emit(P::Fnma, &[f, four, n]);
        let h = self.emit(P::Mul, &[n, half]);
        let h = self.emit(P::Floor, &[h]);
        let odd = self.emit(P::Fnma, &[h, two, n]);
        let odd = self.emit(P::Ne, &[odd, zero]);
        let v = self.emit(P::Sel, &[odd, c, s]);
        let m = self.emit(P::Neg, &[v]);
        let back = self.emit(P::Le, &[two, n]);
        let v = self.emit(P::Sel, &[back, m, v]);
        self.limit(v, Range { lo: -1.0, hi: 1.0, int: false })
    }

    fn op(&mut self, g: &G, op: Op, kids: [u32; 3], x: [A; 3]) -> A {
        let [a, b, c] = x;
        let truth = |i: usize| g.k[kids[i] as usize] == Kind::Bool;
        match op {
            Op::Add => self.add(a, b),
            Op::Sub => {
                if self.range_of(P::Sub, &x).exact() {
                    if let Some([x, y]) = self.product(b) {
                        return self.emit(P::Fnma, &[x, y, a]);
                    }
                }
                self.emit(P::Sub, &[a, b])
            }
            Op::Mul => self.emit(P::Mul, &[a, b]),
            Op::Div => match self.cval(b) {
                Some(0.0) => self.k(0.0),
                Some(v) if v.to_bits() << 12 == 0 && (1.0 / v).is_normal() => {
                    let v = self.k(1.0 / v);
                    self.emit(P::Mul, &[a, v])
                }
                _ => {
                    let v = self.emit(P::Div, &[a, b]);
                    let r = self.range(b);
                    if r.lo > 0.0 || r.hi < 0.0 {
                        return v;
                    }
                    let zero = self.k(0.0);
                    let none = self.emit(P::Eq, &[b, zero]);
                    self.emit(P::Sel, &[none, zero, v])
                }
            },
            Op::Idiv => self.divide(a, b, false),
            Op::Mod => self.divide(a, b, true),
            Op::Neg => self.emit(P::Neg, &[a]),
            Op::Abs => self.emit(P::Abs, &[a]),
            Op::Sqrt => {
                let zero = self.k(0.0);
                let a = if self.range(a).lo >= 0.0 { a } else { self.emit(P::Max, &[a, zero]) };
                self.emit(P::Sqrt, &[a])
            }
            Op::Floor | Op::Ceil | Op::Trunc | Op::Round if self.range(a).int => a,
            Op::Floor => self.emit(P::Floor, &[a]),
            Op::Ceil => self.emit(P::Ceil, &[a]),
            Op::Trunc => self.emit(P::Trunc, &[a]),
            Op::Round => {
                let h = self.k(0.5);
                let a = self.emit(P::Add, &[a, h]);
                self.emit(P::Floor, &[a])
            }
            Op::Sin => self.sin(a, 0.0),
            Op::Cos => self.sin(a, 1.0),
            Op::INot => {
                let (a, m) = (self.trunc(a), self.k(-1.0));
                self.emit(P::Sub, &[m, a])
            }
            Op::Lt => self.emit(P::Lt, &[a, b]),
            Op::Le => self.emit(P::Le, &[a, b]),
            Op::Eq | Op::Ne if truth(0) && truth(1) => {
                let v = self.truth(P::Xor, a, b);
                if op == Op::Eq {
                    self.not(v)
                } else {
                    v
                }
            }
            // A number is never a truth.
            Op::Eq | Op::Ne if truth(0) || truth(1) => {
                let mut n = |i: usize, a: A| if truth(i) { self.number(a) } else { a };
                let (a, b) = (n(0, a), n(1, b));
                self.emit(if op == Op::Eq { P::Eq } else { P::Ne }, &[a, b])
            }
            Op::Eq => self.emit(P::Eq, &[a, b]),
            Op::Ne => self.emit(P::Ne, &[a, b]),
            Op::BNot => self.not(a),
            Op::BAnd => self.truth(P::And, a, b),
            Op::BOr => self.truth(P::Or, a, b),
            Op::BXor => self.truth(P::Xor, a, b),
            Op::False => self.k(0.0),
            Op::Sel if self.cval(a).is_some() => {
                if self.cval(a) != Some(0.0) {
                    b
                } else {
                    c
                }
            }
            Op::Sel if truth(1) => {
                let n = self.not(a);
                let (x, y) = (self.truth(P::And, a, b), self.truth(P::And, n, c));
                self.truth(P::Or, x, y)
            }
            Op::Sel => self.emit(P::Sel, &[a, b, c]),
            Op::Ln | Op::Log | Op::Atan | Op::Pow | Op::IAnd | Op::IOr | Op::IXor | Op::Shift => self.emit(P::Call(op), &x[..op.arity()]),
        }
    }
    /// A truth as 1 or 0.
    fn number(&mut self, a: A) -> A {
        if self.cval(a).is_some() {
            return a;
        }
        let (one, zero) = (self.k(1.0), self.k(0.0));
        self.emit(P::Sel, &[a, one, zero])
    }
}

const RADIAN: f64 = std::f64::consts::PI / 180.0;
/// Taylor series with the coefficients of fdlibm, for an eighth of a circle.
const SIN: [f64; 6] = [1.589_690_995_211_55e-10, -2.505_076_025_340_686_3e-8, 2.755_731_370_707_006_8e-6, -1.984_126_982_985_795e-4, 8.333_333_333_322_49e-3, -1.666_666_666_666_663_2e-1];
const COS: [f64; 7] = [-1.135_964_755_778_819_5e-11, 2.087_572_321_298_175e-9, -2.755_731_435_139_066_3e-7, 2.480_158_728_947_673e-5, -1.388_888_888_887_411e-3, 4.166_666_666_666_66e-2, -0.5];

/// Sine of an angle in degrees. Taking away whole quarters is exact, so it
/// is right for any angle. Compiled code gives the same to the last bit.
pub fn sin_deg(a: f64, turn: f64) -> f64 {
    let q = (a * (1.0 / 90.0)).round_ties_even();
    let x = q.mul_add(-90.0, a) * RADIAN;
    let z = x * x;
    let poly = |c: &[f64]| c[1..].iter().fold(c[0], |v, &c| v.mul_add(z, c));
    let n = if turn != 0.0 { q + turn } else { q };
    let n = (n * 0.25).floor().mul_add(-4.0, n);
    let odd = (n * 0.5).floor().mul_add(-2.0, n) != 0.0;
    let v = if odd { z.mul_add(poly(&COS), 1.0) } else { (x * z).mul_add(poly(&SIN), x) };
    if n >= 2.0 {
        -v
    } else {
        v
    }
}

impl Lin {
    /// Code computing `roots` from the values in `leaves`, whose ranges are
    /// `known`.
    pub(super) fn build(g: &G, leaves: &[u32], known: &[Range], roots: &[u32]) -> Option<Lin> {
        let n_in = leaves.len();
        let cap = g.e.len();
        let mut ranges = Vec::with_capacity(n_in + cap);
        ranges.extend_from_slice(known);
        let mut l = Lower {
            out: Lin { n_in, consts: Vec::new(), ins: Vec::with_capacity(cap), outs: Vec::with_capacity(roots.len()) },
            ranges,
            known: HashMap::default(),
        };
        let mut at = vec![Z; cap];
        for (i, &id) in leaves.iter().enumerate() {
            if at[id as usize] == Z {
                at[id as usize] = A::V(i as u32);
            }
        }
        let zero = l.k(0.0);
        for &id in leaves {
            if g.k[id as usize] == Kind::Bool {
                if let A::V(i) = at[id as usize] {
                    if (i as usize) < n_in {
                        let v = l.emit(P::Ne, &[A::V(i), zero]);
                        at[id as usize] = v;
                    }
                }
            }
        }
        let mut stack: Vec<(u32, bool)> = Vec::with_capacity(64);
        for &r in roots {
            stack.push((r, false));
            while let Some((id, done)) = stack.pop() {
                if at[id as usize] != Z {
                    continue;
                }
                match g.e[id as usize] {
                    E::In(_) => return None,
                    E::K(ci, _) => {
                        let v = l.k(g.consts[ci as usize]);
                        at[id as usize] = v;
                    }
                    E::Op(op, a, b, c) => {
                        let kids = [a, b, c];
                        let n = op.arity();
                        if done {
                            let mut x = [Z; 3];
                            for i in 0..n {
                                x[i] = at[kids[i] as usize];
                            }
                            let v = l.op(g, op, kids, x);
                            at[id as usize] = v;
                        } else {
                            stack.push((id, true));
                            for &k in kids[..n].iter().rev() {
                                if at[k as usize] == Z {
                                    stack.push((k, false));
                                }
                            }
                        }
                    }
                }
            }
        }
        for &r in roots {
            let mut v = at[r as usize];
            if g.k[r as usize] == Kind::Bool {
                v = l.number(v);
            }
            l.out.outs.push(v);
        }
        l.out.sweep();
        Some(l.out)
    }

    /// Leave out what nothing uses.
    fn sweep(&mut self) {
        let n = self.n_in;
        let mut used = vec![false; self.ins.len()];
        let mark = |a: &A, used: &mut Vec<bool>| {
            if let A::V(v) = *a {
                if v as usize >= n {
                    used[v as usize - n] = true;
                }
            }
        };
        for a in &self.outs {
            mark(a, &mut used);
        }
        for i in (0..self.ins.len()).rev() {
            if used[i] {
                for a in self.ins[i].args() {
                    mark(a, &mut used);
                }
            }
        }
        let mut to = vec![0u32; n + self.ins.len()];
        (0..n).for_each(|i| to[i] = i as u32);
        let mut k = n;
        for (i, &u) in used.iter().enumerate() {
            to[n + i] = k as u32;
            k += u as usize;
        }
        let mut it = used.iter();
        self.ins.retain(|_| *it.next().unwrap());
        let fix = |a: &mut A| {
            if let A::V(v) = a {
                *v = to[*v as usize];
            }
        };
        self.ins.iter_mut().flat_map(|i| i.a.iter_mut()).for_each(fix);
        self.outs.iter_mut().for_each(fix);
    }
}

/// Some of the code of a function; what one gives the next one takes.
#[derive(Debug)]
pub enum Part {
    Once(Lin),
    /// Run `count` times on its own results. Each time has a row of its own
    /// in `table`.
    Table { body: Lin, table: Vec<f64>, count: usize },
}

const MIN_ROUNDS: usize = 16;
const MAX_PERIOD: usize = 512;
/// How many rounds back a value can come from.
const MAX_BACK: usize = 8;

/// Find the loops in code that was written out round by round, where only
/// constants change from one to the next.
pub fn split(l: Lin, out: &mut Vec<Part>) {
    let rolled = roll_best(&l);
    match rolled {
        Some([Part::Once(pre), Part::Table { body, table, count }, Part::Once(post)]) => {
            split(pre, out);
            out.push(Part::Table { body, table, count });
            split(post, out);
        }
        _ => out.push(Part::Once(l)),
    }
}

fn roll_best(l: &Lin) -> Option<[Part; 3]> {
    let (n, n_in) = (l.ins.len(), l.n_in);
    if n < 256 {
        return None;
    }
    let same = |i: usize, p: usize| {
        let (x, y) = (&l.ins[i], &l.ins[i + p]);
        x.p == y.p
            && x.args().iter().zip(y.args()).all(|(a, b)| match (a, b) {
                (A::V(a), A::V(b)) => *b as usize == *a as usize + p || a == b,
                (A::C(_), A::C(_)) => true,
                _ => false,
            })
    };
    let mid = n / 2;
    let base_p = (1..=MAX_PERIOD.min(n / 8)).find(|&p| (mid..(mid + (4 * p).max(64)).min(n - p)).all(|i| same(i, p)))?;
    // Estimate `back` from one period at `mid` so we try `base_p * back` first
    // without building and discarding `table`/`pre`/`post` for `base_p`.
    let mut est_back = 1usize;
    for o in 0..base_p {
        for (j, a) in l.ins[mid + o].args().iter().enumerate() {
            if let (A::V(v), A::V(v2)) = (*a, l.ins[mid + o + base_p].a[j]) {
                if v != v2 && (v as usize) < n_in + mid {
                    let b = -(v as isize - n_in as isize - mid as isize).div_euclid(base_p as isize);
                    if (2..=MAX_BACK as isize).contains(&b) {
                        est_back = est_back.max(b as usize);
                    }
                }
            }
        }
    }
    if est_back >= 2 {
        if let Some((parts, _)) = roll_p(l, base_p * est_back) {
            return Some(parts);
        }
    }
    let once = roll_p(l, base_p);
    match &once {
        Some((_, back @ 2..)) if *back != est_back => roll_p(l, base_p * *back).or(once).map(|r| r.0),
        _ => once.map(|r| r.0),
    }
}

/// Roll a loop with period `p`. Also tells how far back it looks.
fn roll_p(l: &Lin, p: usize) -> Option<([Part; 3], usize)> {
    let (n, n_in) = (l.ins.len(), l.n_in);
    let mid = n / 2;
    if p == 0 || mid + p >= n {
        return None;
    }
    // The same operation, with operands that moved along or stayed.
    let same = |i: usize, p: usize| {
        let (x, y) = (&l.ins[i], &l.ins[i + p]);
        x.p == y.p
            && x.args().iter().zip(y.args()).all(|(a, b)| match (a, b) {
                (A::V(a), A::V(b)) => *b as usize == *a as usize + p || a == b,
                (A::C(_), A::C(_)) => true,
                _ => false,
            })
    };
    let mut s = mid;
    while s > 0 && same(s - 1, p) {
        s -= 1;
    }
    let mut e = mid;
    while e + p < n && same(e, p) {
        e += 1;
    }
    let end = e + p;
    // Leave some rounds before: what a round reads from earlier ones is there.
    let mut rounds = (end - s) / p;
    let mut skip = 0;
    let reach = |s: usize| {
        (0..p).all(|o| {
            l.ins[s + o].args().iter().zip(l.ins[s + o + p].args()).all(|(a, b)| match (a, b) {
                (A::V(a), A::V(b)) if a == b => (*a as usize) < n_in + s,
                _ => true,
            })
        })
    };
    while rounds >= MIN_ROUNDS && !reach(s) && skip < MAX_BACK {
        s += p;
        rounds -= 1;
        skip += 1;
    }
    if rounds < MIN_ROUNDS || !reach(s) {
        return None;
    }
    let end = s + rounds * p;
    // Every operand does the same in every round: it stays, or comes from
    // the same distance.
    let stays = |o: usize, j: usize| matches!((l.ins[s + o].a[j], l.ins[s + o + p].a[j]), (A::V(a), A::V(b)) if a == b);
    let mut o = 0usize;
    let mut round_off = p;
    for i in s + p..end {
        for (j, a) in l.ins[i].args().iter().enumerate() {
            if let (A::V(v), A::V(first)) = (*a, l.ins[s + o].a[j]) {
                let want = if stays(o, j) { first as usize } else { first as usize + round_off };
                if v as usize != want {
                    return None;
                }
            }
        }
        o += 1;
        if o == p {
            o = 0;
            round_off += p;
        }
    }
    // The state: values from outside, and results `back` rounds ago.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    enum S {
        Out(u32),
        Back(usize, usize),
    }
    let mut state: Vec<S> = Vec::new();
    let mut place: HashMap<S, u32> = HashMap::default();
    let mut slot = |x: S| {
        if let S::Back(o, b) = x {
            for b in 1..b {
                let y = S::Back(o, b);
                place.entry(y).or_insert_with(|| {
                    state.push(y);
                    state.len() as u32 - 1
                });
            }
        }
        *place.entry(x).or_insert_with(|| {
            state.push(x);
            state.len() as u32 - 1
        })
    };
    // Offset in its round and rounds back, for a value before `from`.
    let back = |v: usize, from: usize| -> Option<S> {
        let i = v as isize - n_in as isize - from as isize;
        let (o, b) = (i.rem_euclid(p as isize) as usize, -i.div_euclid(p as isize));
        (b as usize <= MAX_BACK).then_some(S::Back(o, b as usize))
    };
    let mut ins: Vec<I> = Vec::with_capacity(p);
    let mut holes: Vec<(usize, usize)> = Vec::new();
    let mut consts: Vec<f64> = Vec::new();
    for o in 0..p {
        let mut i = l.ins[s + o];
        for j in 0..i.p.arity() {
            i.a[j] = match i.a[j] {
                A::C(c) => {
                    let c = l.consts[c as usize];
                    let fixed = (1..rounds).all(|r| matches!(l.ins[s + o + r * p].a[j], A::C(x) if l.consts[x as usize].to_bits() == c.to_bits()));
                    if fixed {
                        consts.push(c);
                        A::C(consts.len() as u32 - 1)
                    } else {
                        holes.push((o, j));
                        A::T(holes.len() as u32 - 1)
                    }
                }
                A::V(v) if stays(o, j) => A::V(slot(S::Out(v))),
                A::V(v) if v as usize >= n_in + s => A::V(u32::MAX - (v - (n_in + s) as u32)),
                A::V(v) => A::V(slot(back(v as usize, s)?)),
                A::T(_) => return None,
            };
        }
        ins.push(i);
    }
    // What comes after, with what it needs of before.
    let mut post = Lin { n_in: 0, consts: l.consts.clone(), ins: l.ins[end..].to_vec(), outs: l.outs.clone() };
    let mut late: Vec<(u32, u32)> = Vec::new();
    for a in post.ins.iter().flat_map(|i| i.args()).chain(&post.outs) {
        if let A::V(v) = *a {
            if (v as usize) < n_in + s {
                late.push((v, slot(S::Out(v))));
            } else if (v as usize) < n_in + end {
                late.push((v, slot(back(v as usize, end)?)));
            }
        }
    }
    let late: HashMap<u32, u32> = late.into_iter().collect();
    let width = state.len();
    if width > 64 {
        return None;
    }
    let moved = |a: &mut A| {
        if let A::V(v) = a {
            *v = late.get(v).copied().unwrap_or_else(|| (*v as usize - n_in - end + width) as u32);
        }
    };
    post.n_in = width;
    for i in &mut post.ins {
        let n = i.p.arity();
        i.a[..n].iter_mut().for_each(moved);
    }
    post.outs.iter_mut().for_each(moved);
    // Results of the same round.
    for a in ins.iter_mut().flat_map(|i| {
        let n = i.p.arity();
        i.a[..n].iter_mut()
    }) {
        if let A::V(v) = a {
            if *v > u32::MAX - p as u32 {
                *v = width as u32 + (u32::MAX - *v);
            }
        }
    }
    // Between rounds there are only numbers.
    let truth = |v: usize| v >= n_in && l.ins[v - n_in].p.truth();
    if state.iter().any(|x| match *x {
        S::Out(v) => truth(v as usize),
        S::Back(o, _) => truth(n_in + s + o),
    }) {
        return None;
    }
    let first: Option<Vec<A>> = state
        .iter()
        .map(|x| match *x {
            S::Out(v) => Some(A::V(v)),
            S::Back(o, b) => (n_in + s + o).checked_sub(b * p).map(|v| A::V(v as u32)),
        })
        .collect();
    let outs = state
        .iter()
        .map(|x| match *x {
            S::Out(_) => A::V(place[x]),
            S::Back(o, 1) => A::V((width + o) as u32),
            S::Back(o, b) => A::V(place[&S::Back(o, b - 1)]),
        })
        .collect();
    let mut table = Vec::with_capacity(rounds * holes.len());
    for r in 0..rounds {
        for &(o, j) in &holes {
            let A::C(c) = l.ins[s + o + r * p].a[j] else { return None };
            table.push(l.consts[c as usize]);
        }
    }
    let mut pre = Lin { n_in, consts: l.consts.clone(), ins: l.ins[..s].to_vec(), outs: first? };
    pre.sweep();
    let body = Lin { n_in: width, consts, ins, outs };
    let back = state.iter().map(|x| if let S::Back(_, b) = x { *b } else { 1 }).max().unwrap_or(1);
    Some(([Part::Once(pre), Part::Table { body, table, count: rounds }, Part::Once(post)], back))
}

// ---------------------------------------------------------------------------
// Registers

/// Where each value lives. Inputs start in the first ones.
pub struct Places {
    pub of: Vec<u32>,
    pub count: usize,
}

/// Give registers out again after the last use of what they held. `own`
/// tells which values take part; results go where they will be wanted.
pub fn allocate(l: &Lin, own: impl Fn(usize) -> bool) -> Places {
    let total = l.n_in + l.ins.len();
    let mut last = vec![0usize; total];
    for (i, ins) in l.ins.iter().enumerate() {
        for a in ins.args() {
            if let A::V(v) = a {
                last[*v as usize] = i + 1;
            }
        }
    }
    let mut wish = vec![u32::MAX; total];
    for (s, a) in l.outs.iter().enumerate() {
        if let A::V(v) = a {
            last[*v as usize] = usize::MAX;
            if wish[*v as usize] == u32::MAX {
                wish[*v as usize] = s as u32;
            }
        }
    }
    let mut of = vec![u32::MAX; total];
    let mut free: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
    let mut count = 0;
    for v in 0..l.n_in {
        if own(v) {
            of[v] = v as u32;
            count = v + 1;
            if last[v] == 0 {
                free.insert(v as u32);
            }
        }
    }
    for (i, ins) in l.ins.iter().enumerate() {
        for a in ins.args() {
            if let A::V(v) = a {
                let v = *v as usize;
                if last[v] == i + 1 && of[v] != u32::MAX {
                    free.insert(of[v]);
                }
            }
        }
        let v = l.n_in + i;
        if !own(v) {
            continue;
        }
        let r = if free.remove(&wish[v]) {
            wish[v]
        } else {
            free.pop_first().unwrap_or_else(|| {
                count += 1;
                count as u32 - 1
            })
        };
        of[v] = r;
        if last[v] == 0 {
            free.insert(r);
        }
    }
    Places { of, count }
}

/// Order copies (to, from) that happen at once, so that none overwrites
/// what another has yet to read. `spare` breaks circles.
pub fn order(mut moves: Vec<(u32, u32)>, spare: u32) -> Vec<(u32, u32)> {
    moves.retain(|m| m.0 != m.1);
    let mut out = Vec::new();
    while !moves.is_empty() {
        if let Some(i) = moves.iter().position(|m| moves.iter().all(|o| o.1 != m.0)) {
            out.push(moves.swap_remove(i));
        } else {
            let from = moves[0].1;
            out.push((spare, from));
            moves.iter_mut().filter(|m| m.1 == from).for_each(|m| m.1 = spare);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Interpreter

/// Points at a time.
pub const LANES: usize = 64;
type Reg = [f64; LANES];

/// Code with registers, for [`LANES`] points at a time.
pub struct Interp {
    n_in: usize,
    regs: usize,
    ins: Vec<(P, u32, [A; 3])>,
    consts: Vec<f64>,
    moves: Vec<(u32, u32)>,
    set: Vec<(u32, f64)>,
}

impl Interp {
    pub fn new(l: &Lin) -> Interp {
        let pl = allocate(l, |_| true);
        let ins = l.ins.iter().enumerate().map(|(i, x)| {
            let mut a = x.a;
            a.iter_mut().for_each(|a| {
                if let A::V(v) = a {
                    *v = pl.of[*v as usize];
                }
            });
            (x.p, pl.of[l.n_in + i], a)
        });
        let (mut moves, mut set) = (Vec::new(), Vec::new());
        for (s, a) in l.outs.iter().enumerate() {
            match *a {
                A::V(v) => moves.push((s as u32, pl.of[v as usize])),
                A::C(c) => set.push((s as u32, l.consts[c as usize])),
                A::T(_) => unreachable!(),
            }
        }
        let regs = pl.count.max(l.outs.len()) + 1;
        Interp { n_in: l.n_in, regs, ins: ins.collect(), consts: l.consts.clone(), moves: order(moves, regs as u32 - 1), set }
    }

    /// Run `rounds` times over `st`, which holds the inputs one after the
    /// other, and gets the results in their place.
    pub fn run(&self, st: &mut [f64], rounds: usize, table: &[f64], r: &mut Vec<Reg>) {
        if r.len() < self.regs {
            r.resize(self.regs, [0.0; LANES]);
        }
        for (r, s) in r.iter_mut().zip(st.as_chunks::<LANES>().0).take(self.n_in) {
            *r = *s;
        }
        let row = if rounds > 0 { table.len() / rounds } else { 0 };
        for k in 0..rounds {
            self.once(r, &table[k * row..][..row]);
            for &(to, from) in &self.moves {
                r[to as usize] = r[from as usize];
            }
            for &(to, v) in &self.set {
                r[to as usize] = [v; LANES];
            }
        }
        for (s, r) in st.as_chunks_mut::<LANES>().0.iter_mut().zip(r.iter()) {
            *s = *r;
        }
    }

    fn once(&self, r: &mut [Reg], row: &[f64]) {
        let base = r.as_mut_ptr();
        let mut spare = [[0.0; LANES]; 3];
        for (p, dst, a) in &self.ins {
            for (j, a) in a[..p.arity()].iter().enumerate() {
                match *a {
                    A::C(c) => spare[j] = [self.consts[c as usize]; LANES],
                    A::T(t) => spare[j] = [row[t as usize]; LANES],
                    A::V(v) => assert!((v as usize) < self.regs),
                }
            }
            // SAFETY: the registers exist (checked just above, and in `run`).
            // The result may go where an operand was: hence the pointers.
            let at = |j: usize| -> *const f64 {
                match a[j] {
                    A::V(v) => unsafe { base.add(v as usize) as *const f64 },
                    _ => spare[j].as_ptr(),
                }
            };
            assert!((*dst as usize) < self.regs);
            let d = unsafe { base.add(*dst as usize) as *mut f64 };
            let (x, y, z) = (at(0), if p.arity() > 1 { at(1) } else { at(0) }, if p.arity() > 2 { at(2) } else { at(0) });
            macro_rules! all {
                (|$a:ident, $b:ident, $c:ident| $f:expr) => {
                    for l in 0..LANES / 8 {
                        unsafe {
                            let $a = *(x as *const [f64; 8]).add(l);
                            let $b = *(y as *const [f64; 8]).add(l);
                            let $c = *(z as *const [f64; 8]).add(l);
                            let _ = ($b, $c);
                            *(d as *mut [f64; 8]).add(l) = std::array::from_fn(|i| {
                                let ($a, $b, $c) = ($a[i], $b[i], $c[i]);
                                let _ = ($b, $c);
                                $f
                            });
                        }
                    }
                };
            }
            let t = |v: bool| v as u8 as f64;
            match *p {
                P::Add => all!(|a, b, c| a + b),
                P::Sub => all!(|a, b, c| a - b),
                P::Mul => all!(|a, b, c| a * b),
                P::Div => all!(|a, b, c| a / b),
                P::Max => all!(|a, b, c| if a > b { a } else { b }),
                P::Fma => all!(|a, b, c| a.mul_add(b, c)),
                P::Fnma => all!(|a, b, c| (-a).mul_add(b, c)),
                P::Sqrt => all!(|a, b, c| a.sqrt()),
                P::Abs => all!(|a, b, c| a.abs()),
                P::Neg => all!(|a, b, c| -a),
                P::Floor => all!(|a, b, c| a.floor()),
                P::Ceil => all!(|a, b, c| a.ceil()),
                P::Trunc => all!(|a, b, c| a.trunc()),
                P::Even => all!(|a, b, c| a.round_ties_even()),
                P::Lt => all!(|a, b, c| t(a < b)),
                P::Le => all!(|a, b, c| t(a <= b)),
                P::Eq => all!(|a, b, c| t(a == b)),
                P::Ne => all!(|a, b, c| t(a != b)),
                P::And => all!(|a, b, c| a * b),
                P::Or => all!(|a, b, c| if a > b { a } else { b }),
                P::Xor => all!(|a, b, c| (a - b).abs()),
                P::Not => all!(|a, b, c| 1.0 - a),
                P::Sel => all!(|a, b, c| if a != 0.0 { b } else { c }),
                P::Call(op) => all!(|a, b, c| ap(op, a, b, 0.0)),
            }
        }
    }
}
