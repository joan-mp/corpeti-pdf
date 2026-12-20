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
    pub fn add(&mut self, op: &[u8], path: bool, first: Option<f64>, weight: u32, end: Place) {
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
        self.atoms.push(Atom { kind, end, weight, open });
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
                    self.atoms.push(Atom { kind: Kind::Skip, end, weight, open: false });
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
            p.add(op.as_bytes(), op == "path", Some(if op == "Tr" { 7.0 } else { 0.0 }), 1, Place { op: i as u32 + 1, ..Default::default() });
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

    #[test]
    fn large_groups_are_divided() {
        let inner = "q path f Q ".repeat(100);
        let p = plan(&format!("q {inner}Q"));
        assert_eq!(p, format!("D {}D", "S4 ".repeat(100)));
    }
}
