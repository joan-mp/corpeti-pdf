//! Machine code for x86-64 with AVX-512: values stay in registers, and
//! several groups of eight points advance together, so that the units have
//! work while a group waits for its last result. Code for 32 bits has groups
//! of sixteen, and rounds towards zero.

use super::code::{allocate, order, Lin, A, P};

/// f(state, rounds, table, constants, room for what finds no register)
type Run = unsafe extern "sysv64" fn(*mut u8, u64, *const u8, *const u8, *mut f64);

pub struct Jit {
    map: memmap2::Mmap,
    /// The bits of numbers of the size the code is for.
    consts: Vec<u8>,
    half: bool,
    /// Groups of as many points as a register has.
    groups: usize,
    n_in: usize,
    n_out: usize,
    row: usize,
    spill: usize,
}

/// Registers for values; the last two are for passing things around.
const VALUES: usize = 30;
const TMP: [u8; 2] = [30, 31];
const RDI: u8 = 7;
const RDX: u8 = 2;
const RCX: u8 = 1;
const R8: u8 = 8;

#[derive(Clone, Copy, PartialEq)]
enum Loc {
    Reg(u8),
    /// Base, offset, and whether it is one number for all points.
    Mem(u8, i32, bool),
}

/// Instructions: opcode, map (1: 0F, 2: 0F38, 3: 0F3A), prefix.
type Opc = (u8, u8, u8);
const MOV: Opc = (0x28, 1, 1);
const LOAD: Opc = (0x10, 1, 1);
const STORE: Opc = (0x11, 1, 1);
const ADD: Opc = (0x58, 1, 1);
const MUL: Opc = (0x59, 1, 1);
const SUB: Opc = (0x5C, 1, 1);
const DIV: Opc = (0x5E, 1, 1);
const MAX: Opc = (0x5F, 1, 1);
const SQRT: Opc = (0x51, 1, 1);
const CMP: Opc = (0xC2, 1, 1);
const AND: Opc = (0xDB, 1, 1);
const XOR: Opc = (0xEF, 1, 1);
const SPREAD: Opc = (0x19, 2, 1);
const BLEND: Opc = (0x65, 2, 1);
const ROUND: Opc = (0x09, 3, 1);

/// What an instruction for 64-bit numbers is for those of 32 bits.
fn halved((code, map, pp): Opc) -> Opc {
    match (code, map) {
        (0xDB | 0xEF, 1) => (code, map, pp),
        (_, 1) => (code, map, 0),
        (0x19, 2) => (0x18, map, pp),
        (0x09, 3) => (0x08, map, pp),
        _ => (code, map, pp),
    }
}

/// The code, and whether it is for numbers of 32 bits.
struct Asm(Vec<u8>, bool);

impl Asm {
    /// op dst, src, rm, with mask `k` (and zeros where it is off).
    fn evex(&mut self, o: Opc, dst: u8, src: u8, rm: Loc, k: u8, zero: bool) {
        let one = o == SPREAD;
        let (code, map, pp) = if self.1 { halved(o) } else { o };
        let (x, b, bcst) = match rm {
            Loc::Reg(r) => (r >> 4 & 1, r >> 3 & 1, false),
            Loc::Mem(base, _, s) => (0, base >> 3 & 1, s),
        };
        let not = |bit: u8| (bit & 1) ^ 1;
        self.0.push(0x62);
        self.0.push(not(dst >> 3) << 7 | not(x) << 6 | not(b) << 5 | not(dst >> 4) << 4 | map);
        self.0.push((!self.1 as u8) << 7 | (!src & 15) << 3 | 1 << 2 | pp);
        self.0.push((zero as u8) << 7 | 2 << 5 | (bcst as u8) << 4 | not(src >> 4) << 3 | k);
        self.0.push(code);
        match rm {
            Loc::Reg(r) => self.0.push(0xC0 | (dst & 7) << 3 | r & 7),
            Loc::Mem(base, at, s) => {
                // One number is addressed in units of its size, all in
                // units of 64.
                let unit = if s || one { self.size() } else { 64 };
                let m = (dst & 7) << 3 | base & 7;
                if at % unit == 0 && (-128..128).contains(&(at / unit)) {
                    self.0.extend([0x40 | m, (at / unit) as i8 as u8]);
                } else {
                    self.0.push(0x80 | m);
                    self.0.extend(at.to_le_bytes());
                }
            }
        }
    }
    /// Bytes of a number.
    fn size(&self) -> i32 {
        if self.1 { 4 } else { 8 }
    }
    fn op(&mut self, o: Opc, dst: u8, src: u8, rm: Loc) {
        self.evex(o, dst, src, rm, 0, false)
    }
    fn mov(&mut self, dst: u8, from: Loc) {
        match from {
            Loc::Reg(r) if r == dst => {}
            Loc::Reg(_) => self.op(MOV, dst, 0, from),
            Loc::Mem(b, at, true) => self.op(SPREAD, dst, 0, Loc::Mem(b, at, false)),
            Loc::Mem(..) => self.op(LOAD, dst, 0, from),
        }
    }
    /// The operand in a register; `tmp` if it has none.
    fn reg(&mut self, a: Loc, tmp: u8) -> u8 {
        match a {
            Loc::Reg(r) => r,
            m => {
                self.mov(tmp, m);
                tmp
            }
        }
    }
    /// Masks: dst = a op b.
    fn mask(&mut self, code: u8, dst: u8, a: u8, b: u8) {
        self.0.extend([0xC5, 0x80 | (!a & 15) << 3 | 1 << 2, code, 0xC0 | dst << 3 | b]);
    }
}

impl Jit {
    /// `half`: for numbers of 32 bits.
    pub fn new(l: &Lin, row: usize, half: bool) -> Option<Jit> {
        if !std::arch::is_x86_feature_detected!("avx512f") || l.ins.len() > 1 << 20 || l.ins.iter().any(|i| matches!(i.p, P::Call(_))) {
            return None;
        }
        let truth = |v: usize| v >= l.n_in && l.ins[v - l.n_in].p.truth();
        let (nums, masks) = (allocate(l, |v| !truth(v)), allocate(l, truth));
        let need = nums.count.max(l.outs.len());

        // Count loop-invariant constant uses so we can hoist the hottest ones
        // into spare ZMM registers outside the loop.
        let mut cuses = vec![0u32; l.consts.len()];
        for ins in &l.ins {
            for a in ins.args() {
                if let A::C(idx) = *a {
                    cuses[idx as usize] += 1;
                }
            }
        }
        let distinct_consts = cuses.iter().filter(|&&n| n > 0).count();
        let max_g = (1..=8).rev().find(|g| need <= VALUES / g && masks.count <= 7 / g).unwrap_or(1);
        // On tight loops, leave room for up to 4 hot constants if we still
        // keep at least 4 independent vector groups in flight.
        let want_hoist = if l.ins.len() <= 256 { distinct_consts.min(4) } else { 0 };
        let groups = if want_hoist > 0 && VALUES.saturating_sub(need * max_g) < want_hoist {
            (4..=max_g).rev().find(|g| need * g + want_hoist <= VALUES && masks.count <= 7 / g).unwrap_or(max_g)
        } else {
            max_g
        };

        let spare_start = need * groups;
        let spare_regs = VALUES.saturating_sub(spare_start);
        let mut const_reg: Vec<Option<u8>> = vec![None; l.consts.len()];
        let mut hoisted: Vec<(usize, u8)> = Vec::new();
        if spare_regs > 0 && distinct_consts > 0 {
            let mut order_c: Vec<(u32, usize)> = cuses.iter().enumerate().filter(|&(_, &n)| n > 0).map(|(i, &n)| (n, i)).collect();
            order_c.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            for (slot_i, &(_, ci)) in order_c.iter().take(spare_regs).enumerate() {
                let reg = (spare_start + slot_i) as u8;
                const_reg[ci] = Some(reg);
                hoisted.push((ci, reg));
            }
        }

        // With too many truths, the last two registers pass around those that
        // live in memory, behind the numbers there.
        let held = if masks.count * groups <= 7 { 7 } else { 5 };
        let spill = (need * groups).saturating_sub(VALUES) * 64;

        let mut c = Asm(Vec::with_capacity(l.ins.len() * groups * 10 + 1024), half);
        let size = c.size();
        let mut consts = Vec::with_capacity((l.consts.len() + 2) * size as usize);
        let sign = l.consts.len() as i32 * size;
        if half {
            l.consts.iter().for_each(|&v| consts.extend((v as f32).to_le_bytes()));
            [1u32 << 31, !0 >> 1].iter().for_each(|v| consts.extend(v.to_le_bytes()));
        } else {
            l.consts.iter().for_each(|&v| consts.extend(v.to_le_bytes()));
            [1u64 << 63, !0 >> 1].iter().for_each(|v| consts.extend(v.to_le_bytes()));
        }
        let place = |p: u32, g: usize| {
            let r = p as usize * groups + g;
            if r < VALUES {
                Loc::Reg(r as u8)
            } else {
                Loc::Mem(R8, (r - VALUES) as i32 * 64, false)
            }
        };
        let loc = |a: A, g: usize| match a {
            A::V(v) => place(nums.of[v as usize], g),
            A::C(ci) => match const_reg[ci as usize] {
                Some(r) => Loc::Reg(r),
                None => Loc::Mem(RCX, ci as i32 * size, true),
            },
            A::T(t) => Loc::Mem(RDX, t as i32 * size, true),
        };
        let kreg = |a: A, g: usize| match a {
            A::V(v) => Some(masks.of[v as usize] as usize * groups + g + 1),
            _ => None,
        };
        let kmem = |c: &mut Asm, code: u8, r: u8, k: usize| {
            c.0.extend([0xC4, 0xC1, 0x78, code, 0x80 | r << 3]);
            c.0.extend(((spill + k * 8) as i32).to_le_bytes());
        };
        let kget = |c: &mut Asm, a: A, g: usize, tmp: u8| -> Option<u8> {
            let k = kreg(a, g)?;
            if k <= held {
                return Some(k as u8);
            }
            kmem(c, 0x90, tmp, k);
            Some(tmp)
        };
        let slot = |s: usize, g: usize| Loc::Mem(RDI, ((s * groups + g) * 64) as i32, false);

        let put = |c: &mut Asm, to: Loc, from: Loc| match to {
            Loc::Reg(r) => c.mov(r, from),
            Loc::Mem(..) => {
                let r = c.reg(from, TMP[1]);
                c.op(STORE, r, 0, to);
            }
        };
        for s in 0..l.n_in {
            (0..groups).for_each(|g| put(&mut c, place(s as u32, g), slot(s, g)));
        }
        for &(ci, reg) in &hoisted {
            c.mov(reg, Loc::Mem(RCX, ci as i32 * size, true));
        }
        // What rounding is set to goes behind all else in the room, and then
        // comes the one that goes towards zero.
        let control = spill + (masks.count * groups + 1) * 8;
        let set = |c: &mut Asm, op: &[u8], at: usize| {
            c.0.extend(op);
            c.0.extend((at as i32).to_le_bytes());
        };
        if half {
            set(&mut c, &[0x41, 0x0F, 0xAE, 0x98], control); // stmxcsr [r8 + control]
            set(&mut c, &[0x41, 0xC7, 0x80], control + 4); // mov dword [r8 + control + 4], ...
            c.0.extend(0x7F80u32.to_le_bytes());
            set(&mut c, &[0x41, 0x0F, 0xAE, 0x90], control + 4); // ldmxcsr
        }
        let head = c.0.len();
        for (i, ins) in l.ins.iter().enumerate() {
            let v = A::V((l.n_in + i) as u32);
            for g in 0..groups {
                if ins.p.truth() {
                    let k = kreg(v, g)?;
                    let d = if k <= held { k as u8 } else { 6 };
                    match ins.p {
                        P::And | P::Or | P::Xor => {
                            let (a, b) = (kget(&mut c, ins.a[0], g, 6)?, kget(&mut c, ins.a[1], g, 7)?);
                            let code = match ins.p {
                                P::And => 0x41,
                                P::Or => 0x45,
                                _ => 0x47,
                            };
                            c.mask(code, d, a, b);
                        }
                        P::Not => {
                            let a = kget(&mut c, ins.a[0], g, 6)?;
                            c.0.extend([0xC5, 0xF8, 0x44, 0xC0 | d << 3 | a]);
                        }
                        p => {
                            let a = c.reg(loc(ins.a[0], g), TMP[0]);
                            c.op(CMP, d, a, loc(ins.a[1], g));
                            c.0.push(match p {
                                P::Lt => 17,
                                P::Le => 18,
                                P::Eq => 0,
                                _ => 4,
                            });
                        }
                    }
                    if k > held {
                        kmem(&mut c, 0x91, d, k);
                    }
                    continue;
                }
                let home = loc(v, g);
                let d = if let Loc::Reg(r) = home { r } else { TMP[0] };
                let x = |j: usize| loc(ins.a[j], g);
                match ins.p {
                    P::Add | P::Sub | P::Mul | P::Div | P::Max => {
                        let (mut a_loc, mut b_loc) = (x(0), x(1));
                        if matches!(ins.p, P::Add | P::Mul) && matches!(a_loc, Loc::Mem(..)) && matches!(b_loc, Loc::Reg(_)) {
                            std::mem::swap(&mut a_loc, &mut b_loc);
                        }
                        let a = c.reg(a_loc, TMP[1]);
                        let o = match ins.p {
                            P::Add => ADD,
                            P::Sub => SUB,
                            P::Mul => MUL,
                            P::Div => DIV,
                            _ => MAX,
                        };
                        c.op(o, d, a, b_loc);
                    }
                    P::Neg | P::Abs => {
                        let a = c.reg(x(0), TMP[1]);
                        let (o, at) = if ins.p == P::Neg { (XOR, sign) } else { (AND, sign + size) };
                        c.op(o, d, a, Loc::Mem(RCX, at, true));
                    }
                    P::Sqrt => c.op(SQRT, d, 0, x(0)),
                    P::Floor | P::Ceil | P::Trunc | P::Even => {
                        c.op(ROUND, d, 0, x(0));
                        c.0.push(match ins.p {
                            P::Floor => 9,
                            P::Ceil => 10,
                            P::Trunc => 11,
                            _ => 8,
                        });
                    }
                    P::Sel => {
                        let k = kget(&mut c, ins.a[0], g, 6)?;
                        let other = c.reg(x(2), TMP[1]);
                        c.evex(BLEND, d, other, x(1), k, false);
                    }
                    P::Fma | P::Fnma => {
                        // 132: d = d * rm + src (or src - d * rm).
                        // 213: d = src * d + rm (or rm - src * d).
                        // 231: d = src * rm + d (or d - src * rm).
                        let (f132, f213, f231) = if ins.p == P::Fma { (0x98, 0xA8, 0xB8) } else { (0x9C, 0xAC, 0xBC) };
                        let (mut a, mut b, z) = (x(0), x(1), x(2));
                        if matches!(a, Loc::Mem(..)) || b == Loc::Reg(d) {
                            std::mem::swap(&mut a, &mut b);
                        }
                        if z == Loc::Reg(d) {
                            let a = c.reg(a, TMP[1]);
                            c.op((f231, 2, 1), d, a, b);
                        } else if a == Loc::Reg(d) && matches!(b, Loc::Mem(..)) {
                            let z = c.reg(z, TMP[1]);
                            c.op((f132, 2, 1), d, z, b);
                        } else if a != Loc::Reg(d) && matches!(b, Loc::Mem(..)) {
                            let a = c.reg(a, TMP[1]);
                            c.mov(d, z);
                            c.op((f231, 2, 1), d, a, b);
                        } else {
                            let b = c.reg(b, TMP[1]);
                            c.mov(d, a);
                            c.op((f213, 2, 1), d, b, z);
                        }
                    }
                    _ => return None,
                }
                if home != Loc::Reg(d) {
                    c.op(STORE, d, 0, home);
                }
            }
        }
        // Results where the inputs were.
        let mut moves = Vec::new();
        for (s, a) in l.outs.iter().enumerate() {
            if let A::V(v) = a {
                moves.push((s as u32, nums.of[*v as usize]));
            }
        }
        let moves = order(moves, u32::MAX);
        for g in 0..groups {
            let at = |p: u32| if p == u32::MAX { Loc::Reg(TMP[0]) } else { place(p, g) };
            moves.iter().for_each(|&(to, from)| put(&mut c, at(to), at(from)));
            for (s, a) in l.outs.iter().enumerate() {
                match a {
                    A::V(_) => {}
                    a => put(&mut c, place(s as u32, g), loc(*a, g)),
                }
            }
        }
        if row > 0 {
            c.0.extend([0x48, 0x81, 0xC2]); // add rdx, row
            c.0.extend((row as i32 * size).to_le_bytes());
        }
        c.0.extend([0x48, 0xFF, 0xCE, 0x0F, 0x85]); // dec rsi; jnz head
        let back = head as i64 - (c.0.len() as i64 + 4);
        c.0.extend(i32::try_from(back).ok()?.to_le_bytes());
        for s in 0..l.outs.len() {
            (0..groups).for_each(|g| {
                let r = c.reg(place(s as u32, g), TMP[0]);
                c.op(STORE, r, 0, slot(s, g));
            });
        }
        if half {
            set(&mut c, &[0x41, 0x0F, 0xAE, 0x90], control);
        }
        c.0.extend([0xC5, 0xF8, 0x77, 0xC3]); // vzeroupper; ret

        // Written first, then made to run: never both at once.
        let mut map = memmap2::MmapMut::map_anon(c.0.len()).ok()?;
        map.copy_from_slice(&c.0);
        let spill = spill / 8 + masks.count * groups + 2;
        Some(Jit { map: map.make_exec().ok()?, consts, half, groups, n_in: l.n_in, n_out: l.outs.len(), row, spill })
    }

    pub fn lanes(&self) -> usize {
        self.groups * if self.half { 16 } else { 8 }
    }

    /// `T` is the kind of number the code is for.
    pub fn run<T: Copy>(&self, st: &mut [T], rounds: usize, table: &[T], spill: &mut Vec<f64>) {
        assert!(size_of::<T>() == if self.half { 4 } else { 8 });
        assert!(st.len() >= self.n_in.max(self.n_out) * self.lanes() && table.len() >= self.row * rounds);
        if rounds == 0 {
            return;
        }
        if spill.len() < self.spill {
            spill.resize(self.spill, 0.0);
        }
        // SAFETY: the code reads and writes the state within the length
        // checked above, reads a row of the table each round, the constants
        // it was made with, and `spill`.
        unsafe {
            let f: Run = std::mem::transmute(self.map.as_ptr());
            f(st.as_mut_ptr().cast(), rounds as u64, table.as_ptr().cast(), self.consts.as_ptr(), spill.as_mut_ptr())
        }
    }
}
