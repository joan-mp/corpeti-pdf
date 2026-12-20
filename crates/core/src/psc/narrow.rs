//! Loops whose numbers are all whole and small are calculated in 32 bits,
//! twice as many points at once, if every step of every round is exact there.

use super::code::{Lin, A, I, P};

/// Whole numbers up to this have a 32-bit float of their own.
const TOP: f64 = 16777216.0;
/// From here to twice as much, floats are just the whole numbers.
const UNIT: f64 = 8388608.0;

/// Whole numbers within limits. The zero without a sign is always meant to
/// be possible; `neg` tells whether the one with it is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Whole {
    lo: f64,
    hi: f64,
    neg: bool,
}

impl Whole {
    fn of(v: f64) -> Option<Whole> {
        Whole { lo: v, hi: v, neg: v == 0.0 && v.is_sign_negative() }.small().filter(|_| v.trunc() == v)
    }
    fn small(self) -> Option<Whole> {
        (self.lo >= -TOP && self.hi <= TOP).then_some(self)
    }
    fn or(self, o: Whole) -> Whole {
        Whole { lo: self.lo.min(o.lo), hi: self.hi.max(o.hi), neg: self.neg || o.neg }
    }
    fn zero(&self) -> bool {
        self.lo <= 0.0 && self.hi >= 0.0
    }
    /// Whether a value is one of these.
    pub fn has(&self, v: f64) -> bool {
        v >= self.lo && v <= self.hi && v.trunc() == v && (self.neg || v != 0.0 || v.is_sign_positive())
    }
}

/// Code for 32-bit floats, for rounding towards zero.
pub struct Narrow {
    pub lin: Lin,
    /// What each value has to be before the first round. It is so again
    /// after every round.
    pub state: Vec<Whole>,
}

/// `body` in 32 bits, if it gives the same there. It runs again and again on
/// its own results, with a row of `table` each time.
pub fn narrow(body: &Lin, table: &[f64], row: usize) -> Option<Narrow> {
    if body.outs.len() != body.n_in {
        return None;
    }
    let mut columns = vec![None::<Whole>; row];
    for r in table.chunks_exact(row.max(1)) {
        for (c, &v) in columns.iter_mut().zip(r) {
            let v = Whole::of(v)?;
            *c = Some(c.map_or(v, |c| c.or(v)));
        }
    }
    let columns: Vec<Whole> = columns.into_iter().collect::<Option<_>>()?;
    // What the values can be between rounds: grows until it holds.
    let mut state = vec![Whole { lo: 0.0, hi: 0.0, neg: false }; body.n_in];
    for _ in 0..2 * body.n_in + 4 {
        let (lin, after) = once(body, &columns, &state)?;
        let next: Vec<Whole> = state.iter().zip(&after).map(|(s, a)| s.or(*a)).collect();
        if next == state {
            return Some(Narrow { lin, state });
        }
        state = next;
    }
    None
}

/// The code for such values before a round, and what they are after it.
fn once(body: &Lin, columns: &[Whole], state: &[Whole]) -> Option<(Lin, Vec<Whole>)> {
    let n = body.n_in;
    let mut out = Lin { n_in: n, consts: body.consts.clone(), ins: Vec::with_capacity(body.ins.len()), outs: body.outs.clone() };
    let mut known: Vec<Option<Whole>> = state.iter().map(|&s| Some(s)).collect();
    let uses = |v: usize| body.ins.iter().flat_map(|i| i.args()).chain(&body.outs).filter(|a| **a == A::V(v as u32)).count();
    let mut quotients: Vec<(usize, A, f64)> = Vec::new();
    for (i, ins) in body.ins.iter().enumerate() {
        let get = |j: usize| match ins.a[j] {
            A::V(v) => known[v as usize],
            A::C(c) => Whole::of(body.consts[c as usize]),
            A::T(t) => Some(columns[t as usize]),
        };
        // A quotient: times the inverse (rounded toward zero by MXCSR in Half),
        // then truncated via `vrndscaleps` (non-destructive 2-op sequence, zero
        // UNIT/-UNIT constant registers needed).
        if let (P::Mul, A::C(c), Some(x)) = (ins.p, ins.a[1], get(0)) {
            let m = (1.0 / body.consts[c as usize]).round();
            let next = body.ins.get(i + 1).filter(|q| q.p == P::Trunc && q.a[0] == A::V((n + i) as u32) && uses(n + i) == 1);
            if next.is_some() && m >= 2.0 && body.consts[c as usize] == (1.0 / m).next_up() {
                let inverse = inverse(m, x)?;
                let k = out.consts.len() as u32;
                out.consts.push(inverse);
                out.ins.push(I { p: P::Mul, a: [ins.a[0], A::C(k), A::C(0)] });
                out.ins.push(I { p: P::Trunc, a: [A::V((n + i) as u32), A::C(0), A::C(0)] });
                known.extend([None, Some(Whole { lo: 0.0, hi: (x.hi / m).floor(), neg: false })]);
                quotients.push((n + i + 1, ins.a[0], m));
                continue;
            }
        }
        if known.len() > n + i {
            continue; // the second half of a quotient
        }
        out.ins.push(*ins);
        let sum = |a: Whole, b: Whole| Whole { lo: a.lo + b.lo, hi: a.hi + b.hi, neg: a.neg && b.neg };
        let minus = |a: Whole| Whole { lo: -a.hi, hi: -a.lo, neg: a.zero() };
        let times = |a: Whole, b: Whole| {
            let p = [a.lo * b.lo, a.lo * b.hi, a.hi * b.lo, a.hi * b.hi];
            let below = a.lo < 0.0 || b.lo < 0.0 || a.neg || b.neg;
            Whole { lo: p.iter().copied().fold(f64::MAX, f64::min), hi: p.iter().copied().fold(f64::MIN, f64::max), neg: (a.zero() || b.zero()) && below }
        };
        let is = match ins.p {
            P::Add => sum(get(0)?, get(1)?),
            P::Sub => sum(get(0)?, minus(get(1)?)),
            P::Mul => times(get(0)?, get(1)?),
            P::Fma => sum(times(get(0)?, get(1)?), get(2)?),
            P::Fnma => {
                let rest = quotients.iter().find(|q| ins.a[0] == A::V(q.0 as u32) && ins.a[2] == q.1);
                match (rest, get(1)?) {
                    (Some(q), m) if m.lo == q.2 && m.hi == q.2 => Whole { lo: 0.0, hi: get(2)?.hi.min(q.2 - 1.0), neg: false },
                    (_, m) => sum(minus(times(get(0)?, m)), get(2)?),
                }
            }
            P::Max => get(0)?.or(get(1)?),
            P::Sel => get(1)?.or(get(2)?),
            P::Neg => minus(get(0)?),
            P::Abs => {
                let a = get(0)?;
                Whole { lo: 0.0, hi: a.hi.max(-a.lo), neg: false }
            }
            P::Floor | P::Ceil | P::Trunc | P::Even => get(0)?,
            P::Lt | P::Le | P::Eq | P::Ne => {
                let _ = (get(0)?, get(1)?);
                known.push(None);
                continue;
            }
            P::And | P::Or | P::Xor | P::Not => {
                known.push(None);
                continue;
            }
            P::Div | P::Sqrt | P::Call(_) => return None,
        };
        known.push(Some(is.small()?));
    }
    let after = body.outs.iter().map(|a| match a {
        A::V(v) => known[*v as usize],
        A::C(c) => Whole::of(body.consts[*c as usize]),
        A::T(t) => Some(columns[*t as usize]),
    });
    Some((out, after.collect::<Option<_>>()?))
}

/// A 32-bit inverse of `m` with which quotients of `x` are right. It is a
/// little too large, and all it adds must be less than what separates a
/// quotient from the next whole number: x * inverse - x / m < 1 / m.
fn inverse(m: f64, x: Whole) -> Option<f64> {
    if m as f32 as f64 != m || x.lo < 0.0 || x.neg || x.hi / m >= UNIT {
        return None;
    }
    let f = (1.0 / m) as f32;
    // 24 bits times 24 bits: exact.
    let f = if (f as f64) * m < 1.0 { f.next_up() as f64 } else { f as f64 };
    (x.hi * (f * m - 1.0) < 1.0).then_some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every quotient there can be, where it is close.
    #[test]
    fn quotients_are_right() {
        let (mut some, mut none) = (0, 0);
        for m in (2..400).chain([777, 4093, 4095, 4096, 4097, 65535, 99991, 8388607, 16777215]) {
            let m = m as f64;
            for hi in [m * 2.0, 4e6, TOP / 2.0 - 1.0, TOP - 24567.0, TOP] {
                let Some(f) = inverse(m, Whole { lo: 0.0, hi, neg: false }) else {
                    none += 1;
                    continue;
                };
                some += 1;
                let last = (hi / m).floor();
                let mut k = 1.0;
                while k <= last {
                    // Just below a multiple and at it. The product is exact.
                    for a in [k * m - 1.0, (k * m + m - 1.0).min(hi), k * m] {
                        assert_eq!((a * f).floor(), (a / m).floor(), "{a} / {m}");
                    }
                    k += if last > 5000.0 { (last / 5000.0).floor() } else { 1.0 };
                }
            }
        }
        assert!(some > 1000 && none > 10, "{some} {none}");
    }
}
