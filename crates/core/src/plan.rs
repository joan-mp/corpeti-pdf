//! What in a batch of operators can be drawn without what is around it.
//!
//! A `q ... Q` leaves nothing behind but what it painted, and neither does a
//! path with its paint operator. Somebody who only wants to know the state
//! further on can leave those out. Such pieces, with the changes of state
//! between them, can be drawn on other cores, each starting with the state
//! there is where it begins.

/// A place in a batch: how many of each there are before it.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Place {
    pub op: u32,
    pub arg: u32,
    pub piece: u32,
    pub image: u32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// Has to be gone through by whoever keeps the state.
    Direct,
    /// Only paints.
    Skip,
    /// Only changes the state, in little time.
    State,
    /// `gs`: changes the state, in little time or not.
    Gs,
}

/// One step of a plan.
#[derive(Clone, Copy, Debug)]
pub struct Atom {
    pub kind: Kind,
    /// Where it ends; it begins where the one before it does.
    pub end: Place,
    /// About how much work it is, in simple operators.
    pub weight: u32,
    /// There is a path or text going on after it.
    pub open: bool,
    pub role: Role,
}

/// What an operator does to the state, if that is all it does.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
#[repr(u8)]
pub enum Role {
    /// Not known: it has to be done, and may look at everything.
    #[default]
    Any,
    /// Only adds to what there is, which nothing else here looks at.
    Add,
    Nothing,
    Begin,
    End,
    Place,
    Move,
    MoveLead,
    Line,
    Lead,
    Font,
    CharSpace,
    WordSpace,
    Scale,
    Rise,
    Mode,
    Fill,
    FillValue,
    Stroke,
    StrokeValue,
    Width,
    Cap,
    Join,
    Miter,
    Dash,
}

const PLACE: u32 = 1;
const LEAD: u32 = 2;
const FILL: u32 = 4;
const FILL_SPACE: u32 = 8;
const STROKE: u32 = 16;
const STROKE_SPACE: u32 = 32;
const ALWAYS: u32 = 1 << 31;

impl Role {
    /// Of an operator and its operands.
    #[inline]
    pub fn of(op: &[u8], a: &[crate::object::Object]) -> Role {
        match op {
            b"cm" => Role::Add,
            b"ET" | b"ri" | b"i" | b"MP" | b"DP" | b"BX" | b"EX" => Role::Nothing,
            b"BMC" | b"BDC" => Role::Begin,
            b"EMC" => Role::End,
            b"BT" => Role::Place,
            b"Tm" => if a.len() >= 6 { Role::Place } else { Role::Nothing },
            b"Td" => Role::Move,
            b"TD" => Role::MoveLead,
            b"T*" => Role::Line,
            b"TL" => Role::Lead,
            b"Tf" if a.first().is_some_and(|o| o.as_name().is_some()) => Role::Font,
            b"Tc" => Role::CharSpace,
            b"Tw" => Role::WordSpace,
            b"Tz" => Role::Scale,
            b"Ts" => Role::Rise,
            b"Tr" => Role::Mode,
            b"g" | b"rg" | b"k" => Role::Fill,
            b"cs" if !a.is_empty() => Role::Fill,
            b"sc" | b"scn" if !a.is_empty() && a.iter().all(|o| o.as_f64().is_some()) => Role::FillValue,
            b"G" | b"RG" | b"K" => Role::Stroke,
            b"CS" if !a.is_empty() => Role::Stroke,
            b"SC" | b"SCN" if !a.is_empty() && a.iter().all(|o| o.as_f64().is_some()) => Role::StrokeValue,
            b"w" => Role::Width,
            b"J" => Role::Cap,
            b"j" => Role::Join,
            b"M" => Role::Miter,
            b"d" => Role::Dash,
            _ => Role::Any,
        }
    }

    /// What it sets, whatever that was, and what it looks at.
    const fn effect(self) -> (u32, u32) {
        match self {
            Role::Any => (ALWAYS, !0),
            Role::Add | Role::Begin | Role::End => (ALWAYS, 0),
            Role::Nothing => (0, 0),
            Role::Place => (PLACE, 0),
            Role::Move => (PLACE, PLACE),
            Role::MoveLead => (PLACE | LEAD, PLACE),
            Role::Line => (PLACE, PLACE | LEAD),
            Role::Lead => (LEAD, 0),
            Role::Fill => (FILL | FILL_SPACE, 0),
            Role::FillValue => (FILL, FILL_SPACE),
            Role::Stroke => (STROKE | STROKE_SPACE, 0),
            Role::StrokeValue => (STROKE, STROKE_SPACE),
            r => (1 << (r as u32 + 4), 0),
        }
    }
}

/// Which of these steps have to be gone through to know the state after them:
/// not those that set what is set again before anybody looks at it. From the
/// last to the first, though what ends a section begun before comes last.
pub fn needed(atoms: &[Atom], from: usize, out: &mut Vec<u32>) {
    const EFFECTS: [(u32, u32); Role::Dash as usize + 1] = {
        // In the order they are declared in.
        let all = [
            Role::Any, Role::Add, Role::Nothing, Role::Begin, Role::End, Role::Place, Role::Move, Role::MoveLead, Role::Line, Role::Lead, Role::Font,
            Role::CharSpace, Role::WordSpace, Role::Scale, Role::Rise, Role::Mode, Role::Fill, Role::FillValue, Role::Stroke, Role::StrokeValue,
            Role::Width, Role::Cap, Role::Join, Role::Miter, Role::Dash,
        ];
        let mut e = [(0, 0); Role::Dash as usize + 1];
        let mut i = 0;
        while i < e.len() {
            assert!(all[i] as usize == i);
            e[i] = all[i].effect();
            i += 1;
        }
        e
    };
    out.clear();
    // What is set again further on.
    let mut again = 0;
    let mut ends = Vec::new();
    for (i, a) in atoms.iter().enumerate().rev() {
        if !matches!(a.kind, Kind::State | Kind::Gs) {
            continue;
        }
        match a.role {
            // A section that is all here leaves nothing.
            Role::End => ends.push((from + i) as u32),
            Role::Begin if ends.pop().is_some() => {}
            r => {
                let (sets, sees) = EFFECTS[r as usize];
                if sets & !again != 0 {
                    again = (again | sets & !ALWAYS) & !sees;
                    out.push((from + i) as u32);
                }
            }
        }
    }
    out.append(&mut ends);
}

/// Groups of more operators than this are divided.
const GROUP: u32 = 256;

struct Frame {
    /// The atom its `q` is.
    atom: usize,
    op: u32,
    marks: u32,
    /// Nothing in it reaches outside.
    closed: bool,
}

#[derive(Default)]
pub struct Planner {
    pub atoms: Vec<Atom>,
    frames: Vec<Frame>,
    /// The first atom of the path that is open.
    path: Option<usize>,
    /// There was a `BT`, and no `ET` yet.
    text: bool,
    /// The first atom that showed text since the place for it was set. What
    /// comes next may be put behind that text.
    shown: Option<usize>,
    /// Text since then went on to other lines.
    lines: bool,
    /// A path that is open was begun here, but has to be gone through.
    known: bool,
    /// Marked sections begun here and not ended.
    marks: u32,
    /// Text is used as a clip, which goes on after it.
    off: bool,
}

impl Planner {
    pub fn with_capacity(atoms: usize) -> Self {
        Planner { atoms: Vec::with_capacity(atoms), ..Default::default() }
    }

    pub fn clear(&mut self) {
        self.atoms.clear();
        self.frames.clear();
        *self = Planner { atoms: std::mem::take(&mut self.atoms), frames: std::mem::take(&mut self.frames), ..Default::default() };
    }

    /// All atoms from `i` on have to be gone through.
    fn direct(&mut self, i: usize) {
        for a in &mut self.atoms[i..] {
            (a.kind, a.open) = (Kind::Direct, false);
        }
    }

    /// The next operator, which ends at `end`. `path` if it is not one but a
    /// path, `first` its first operand if that is a number.
    pub fn add(&mut self, op: &[u8], path: bool, role: Role, first: Option<f64>, weight: u32, end: Place) {
        let at = self.atoms.len();
        let mut kind = Kind::Direct;
        // The place for text is none of what `Q` brings back. In a text that
        // began before the group it matters afterwards.
        if !self.text && matches!(op, b"Tj" | b"TJ" | b"'" | b"\"" | b"Td" | b"TD" | b"Tm" | b"T*") {
            self.frames.iter_mut().for_each(|f| f.closed = false);
        }
        if path {
            // Two in a row are one, which was cut.
            if self.path.is_none() {
                self.path = Some(at);
            }
            kind = Kind::Skip;
        } else {
            match op {
                b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" => {
                    if self.path.take().is_some() {
                        kind = Kind::Skip;
                    } else if !std::mem::take(&mut self.known) {
                        // Of a path begun before all this.
                        self.frames.iter_mut().for_each(|f| f.closed = false);
                    }
                }
                b"w" | b"J" | b"j" | b"M" | b"d" | b"ri" | b"i" | b"cm" | b"rg" | b"RG" | b"g" | b"G" | b"k" | b"K" | b"cs" | b"CS" | b"sc" | b"SC" | b"scn" | b"SCN"
                | b"Tf" | b"Tc" | b"Tw" | b"Tz" | b"TL" | b"Ts" | b"Td" | b"TD" | b"Tm" | b"T*" | b"MP" | b"DP" | b"BX" | b"EX" => kind = Kind::State,
                b"Tr" => {
                    kind = Kind::State;
                    self.off |= first.is_none_or(|v| v >= 4.0);
                }
                b"gs" => kind = Kind::Gs,
                b"BMC" | b"BDC" => {
                    kind = Kind::State;
                    self.marks += 1;
                }
                b"EMC" => {
                    kind = Kind::State;
                    if let Some(f) = self.frames.last_mut().filter(|f| f.marks == self.marks) {
                        f.closed = false;
                    }
                    self.marks = self.marks.saturating_sub(1);
                }
                b"Do" | b"sh" | b"BI" if self.path.is_none() => kind = Kind::Skip,
                // Of a text begun before all this, or in it.
                b"Tj" | b"TJ" | b"'" if (self.text || self.frames.is_empty()) && self.path.is_none() => {
                    kind = Kind::Skip;
                    self.shown.get_or_insert(at);
                    self.lines |= op == b"'";
                }
                b"BT" if !self.text && self.path.is_none() => {
                    kind = Kind::State;
                    self.text = true;
                }
                b"ET" => {
                    if !std::mem::take(&mut self.text) {
                        self.frames.iter_mut().for_each(|f| f.closed = false);
                    }
                    if self.path.is_none() {
                        kind = Kind::State;
                    }
                }
                _ => {}
            }
        }
        // Whatever is done in the middle of a path, or goes on behind text, has
        // to be done by who does the rest of it.
        if kind == Kind::Direct {
            if let Some(i) = self.path.take() {
                self.known = true;
                self.direct(i);
            }
            if let Some(i) = self.shown.take() {
                self.direct(i);
            }
            self.lines = false;
        }
        // These set the place for text anew, the latter from where the line
        // began.
        if !path && (matches!(op, b"Tm" | b"BT" | b"ET") || !self.lines && matches!(op, b"Td" | b"TD" | b"T*")) {
            (self.shown, self.lines) = (None, false);
        }
        let open = kind != Kind::Direct && (self.path.is_some() || self.shown.is_some());
        self.atoms.push(Atom { kind, end, weight, open, role });
        match op {
            _ if path => {}
            b"q" => {
                if self.text {
                    self.frames.iter_mut().for_each(|f| f.closed = false);
                }
                self.frames.push(Frame { atom: at, op: end.op - 1, marks: self.marks, closed: !self.text });
            }
            b"Q" => {
                let Some(f) = self.frames.pop() else { return };
                if f.closed && !self.text && f.marks == self.marks && end.op - f.op <= GROUP {
                    let weight = self.atoms[f.atom..].iter().map(|a| a.weight).sum();
                    self.atoms.truncate(f.atom);
                    self.atoms.push(Atom { kind: Kind::Skip, end, weight, open: false, role: Role::Any });
                } else if let (false, Some(out)) = (f.closed, self.frames.last_mut()) {
                    out.closed = false;
                }
            }
            // Continues a path from before.
            b"m" | b"l" | b"c" | b"v" | b"y" | b"h" | b"re" => self.frames.iter_mut().for_each(|f| f.closed = false),
            _ => {}
        }
    }

    /// No more operators.
    pub fn end(&mut self) {
        if let Some(i) = self.path.into_iter().chain(self.shown).min() {
            self.direct(i);
        }
        if self.off {
            self.atoms.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(text: &str) -> String {
        let mut p = Planner::default();
        for (i, op) in text.split(' ').enumerate() {
            p.add(op.as_bytes(), op == "path", Role::Any, Some(if op == "Tr" { 7.0 } else { 0.0 }), 1, Place { op: i as u32 + 1, ..Default::default() });
        }
        p.end();
        let mut from = 0;
        p.atoms.iter().map(|a| {
            let n = a.end.op - std::mem::replace(&mut from, a.end.op);
            let k = match a.kind { Kind::Direct => "D", Kind::Skip => "S", Kind::State => "t", Kind::Gs => "g" };
            format!("{k}{}{}", if n > 1 { n.to_string() } else { String::new() }, if a.open { "+" } else { "" })
        }).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn what_leaves_nothing_behind_can_be_left_out() {
        // Paths, and groups whatever is in them.
        assert_eq!(plan("w path S rg path f"), "t S+ S t S+ S");
        assert_eq!(plan("q cm path W n Do Q g"), "S7 t");
        assert_eq!(plan("q q path W n q Do Q Q BT Tf Tj ET Q"), "S14");
        // Clips stay, so whoever keeps the state needs them.
        assert_eq!(plan("path W n path f"), "D D D S+ S");
        // Text, up to where the next has a place of its own.
        assert_eq!(plan("BT Tf Td Tj ET"), "t t t S+ t");
        assert_eq!(plan("BT Tj foo Tj ET w"), "t D D S+ t t");
        assert_eq!(plan("Tj ET BT Tj ET"), "S+ t t S+ t");
        assert_eq!(plan("Td Tj Tf Tj Td Tj"), "t S+ t+ S+ t D");
        // Lines that begin by themselves.
        assert_eq!(plan("BT Tj ' Td Tj Tm Tj T* Tj"), "t S+ S+ t+ S+ t S+ t D");
        // Within a group that is in a text, or may be.
        assert_eq!(plan("BT Tj q Tj Q Tj ET"), "t D D D D S+ t");
        assert_eq!(plan("q Tj Q path f"), "D D D S+ S");
        assert_eq!(plan("q Td Q path f"), "D t D S+ S");
        // Not all of it is here.
        assert_eq!(plan("Q path f q path S"), "D S+ S D S+ S");
        assert_eq!(plan("l f q path f Q"), "D D S4");
        assert_eq!(plan("path f path"), "S+ S D");
        assert_eq!(plan("path f BT Tj"), "S+ S t D");
        // Sections that only end, or begin, within a group.
        assert_eq!(plan("BDC q EMC path f Q"), "t D t S+ S D");
        assert_eq!(plan("q BDC path f Q EMC"), "D t S+ S D t");
        assert_eq!(plan("q BDC path f EMC Q"), "S6");
        // What reaches out of an inner group reaches out of the outer one.
        assert_eq!(plan("q q ET Q Q"), "D D t D D");
        // Text that clips.
        assert_eq!(plan("Tr BT Tj ET path f"), "");
    }

    /// The operators needed to know the state after all of `text`.
    fn kept(text: &str) -> String {
        use crate::object::Object;
        let ops: Vec<_> = text.split(", ").map(|o| {
            let mut v: Vec<_> = o.split(' ').collect();
            let op = v.pop().unwrap();
            (op, v.iter().map(|a| a.strip_prefix('/').map_or_else(|| Object::Real(a.parse().unwrap()), |n| Object::Name(crate::object::Name::new(n.as_bytes())))).collect::<Vec<_>>())
        }).collect();
        let mut p = Planner::default();
        for (i, (op, a)) in ops.iter().enumerate() {
            p.add(op.as_bytes(), *op == "path", Role::of(op.as_bytes(), a), None, 1, Place { op: i as u32 + 1, ..Default::default() });
        }
        p.end();
        let mut v = Vec::new();
        needed(&p.atoms, 0, &mut v);
        v.iter().rev().map(|&i| text.split(", ").nth(i as usize).unwrap()).collect::<Vec<_>>().join(", ")
    }

    #[test]
    fn what_is_set_again_is_not_needed() {
        assert_eq!(kept("BT, /F 1 Tf, 1 2 Td, Tj, ET, BT, /G 2 Tf, 3 4 Td, 5 6 Td, Tj, ET"), "BT, /G 2 Tf, 3 4 Td, 5 6 Td");
        // Without a name it sets the size alone.
        assert_eq!(kept("/F 1 Tf, 3 Tf"), "/F 1 Tf, 3 Tf");
        // What a line goes by.
        assert_eq!(kept("BT, 9 TL, T*, 8 TL, T*, 7 TL"), "BT, 9 TL, T*, 8 TL, T*, 7 TL");
        assert_eq!(kept("9 TL, 1 2 TD, 1 0 0 1 5 5 Tm, 7 TL"), "1 0 0 1 5 5 Tm, 7 TL");
        assert_eq!(kept("1 2 TD, 1 0 0 1 5 5 Tm"), "1 2 TD, 1 0 0 1 5 5 Tm");
        assert_eq!(kept("1 0 0 1 5 5 Tm, 1 2 3 Tm"), "1 0 0 1 5 5 Tm");
        // Colors are of their space, and patterns keep what was under them.
        assert_eq!(kept("/A cs, 1 sc, path, f, /B cs, 2 sc, 3 sc, 4 G"), "/B cs, 3 sc, 4 G");
        assert_eq!(kept("1 g, /P scn"), "1 g, /P scn");
        assert_eq!(kept("1 g, 2 g, /P scn, 0 0 1 rg"), "2 g, /P scn, 0 0 1 rg");
        // Others may look at anything.
        assert_eq!(kept("1 w, /E gs, 2 w, 3 w, cm, cm"), "1 w, /E gs, 3 w, cm, cm");
        // Sections that are not all here.
        assert_eq!(kept("EMC, /A BMC, /B BDC, EMC, EMC, /C BMC"), "EMC, /C BMC");
    }

    #[test]
    fn large_groups_are_divided() {
        let inner = "q path f Q ".repeat(100);
        let p = plan(&format!("q {inner}Q"));
        assert_eq!(p, format!("D {}D", "S4 ".repeat(100)));
    }
}
