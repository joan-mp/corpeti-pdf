//! Optional content: which layers the document hides by default.

use crate::document::Document;
use crate::object::{Dict, ObjRef, Object};
use std::collections::HashSet;

#[derive(Default)]
pub struct Layers {
    /// Groups whose state differs from the base state.
    flipped: HashSet<ObjRef>,
    base_off: bool,
    none: bool,
}

impl Layers {
    pub fn new(doc: &Document) -> Layers {
        let none = Layers { none: true, ..Default::default() };
        // For tests: show everything.
        if std::env::var_os("CORPETI_ALL_LAYERS").is_some() {
            return none;
        }
        let Some(cat) = doc.catalog() else { return none };
        let Some(Object::Dict(props)) = cat.get("OCProperties").map(|o| doc.resolve(o)) else { return none };
        let Some(Object::Dict(d)) = props.get("D").map(|o| doc.resolve(o)) else { return none };
        let base_off = d.name("BaseState") == Some(b"OFF");
        let list = |k: &str| d.get(k).map(|o| doc.resolve(o)).and_then(|o| o.as_array().map(|a| a.iter().filter_map(|r| r.as_ref()).collect::<Vec<_>>()));
        let flipped = list(if base_off { "ON" } else { "OFF" }).unwrap_or_default().into_iter().collect();
        Layers { flipped, base_off, none: false }
    }

    /// Whether content tagged with `oc` (a group or a membership) shows.
    pub fn visible(&self, doc: &Document, oc: &Object) -> bool {
        if self.none {
            return true;
        }
        match doc.resolve(oc) {
            Object::Dict(d) if d.is_type("OCMD") => self.member(doc, &d),
            _ => oc.as_ref().is_none_or(|r| self.on(r)),
        }
    }

    fn on(&self, r: ObjRef) -> bool {
        self.flipped.contains(&r) == self.base_off
    }

    fn member(&self, doc: &Document, d: &Dict) -> bool {
        if let Some(v) = d.get("VE").and_then(|e| self.expr(doc, e, 0)) {
            return v;
        }
        let groups: Vec<ObjRef> = match d.get("OCGs") {
            Some(o) => match doc.resolve(o) {
                Object::Array(a) => a.iter().filter_map(|r| r.as_ref()).collect(),
                _ => o.as_ref().into_iter().collect(),
            },
            None => vec![],
        };
        if groups.is_empty() {
            return true;
        }
        let mut on = groups.iter().map(|&r| self.on(r));
        match d.name("P") {
            Some(b"AllOn") => on.all(|v| v),
            Some(b"AnyOff") => on.any(|v| !v),
            Some(b"AllOff") => on.all(|v| !v),
            _ => on.any(|v| v),
        }
    }

    fn expr(&self, doc: &Document, e: &Object, depth: u32) -> Option<bool> {
        if depth > 32 {
            return None;
        }
        match doc.resolve(e) {
            Object::Array(a) => {
                let mut args = a.get(1..)?.iter().map(|e| self.expr(doc, e, depth + 1).unwrap_or(true));
                match a[0].as_name()? {
                    b"And" => Some(args.all(|v| v)),
                    b"Or" => Some(args.any(|v| v)),
                    b"Not" => args.next().map(|v| !v),
                    _ => None,
                }
            }
            _ => e.as_ref().map(|r| self.on(r)),
        }
    }
}
