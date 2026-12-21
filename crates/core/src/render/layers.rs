//! Optional content: which layers the document defines and hides by default.

use crate::document::Document;
use crate::hash::{HashMap, HashSet};
use crate::object::{Dict, ObjRef, Object};
use crate::render::text_string;

/// One entry in the document's Optional Content (layer) tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerItem {
    /// `None` for organizational label headings in `/OCProperties /D /Order`.
    pub id: Option<ObjRef>,
    pub name: String,
    pub level: usize,
    pub visible: bool,
    pub locked: bool,
}

#[derive(Clone, Default)]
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

    /// Build a `Layers` configuration from default state plus explicit user visibility overrides.
    pub fn with_overrides(doc: &Document, overrides: &HashMap<ObjRef, bool>) -> Layers {
        let mut base = Layers::new(doc);
        if base.none {
            return base;
        }
        for (&id, &vis) in overrides {
            let should_flip = vis == base.base_off;
            if should_flip {
                base.flipped.insert(id);
            } else {
                base.flipped.remove(&id);
            }
        }
        base
    }

    /// Enumerate user-facing layers in `/Order` (or `/OCGs` fallback) with their default visibility.
    pub fn list(doc: &Document) -> Vec<LayerItem> {
        let Some(cat) = doc.catalog() else { return Vec::new() };
        let Some(Object::Dict(props)) = cat.get("OCProperties").map(|o| doc.resolve(o)) else { return Vec::new() };
        let default_layers = Layers::new(doc);
        let d_dict = props.get("D").map(|o| doc.resolve(o)).and_then(|o| match o {
            Object::Dict(d) => Some(d),
            _ => None,
        });
        let locked: HashSet<ObjRef> = d_dict
            .as_ref()
            .and_then(|d| d.get("Locked"))
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_array().map(|a| a.iter().filter_map(|r| r.as_ref()).collect()))
            .unwrap_or_default();

        let ocg_name = |r: ObjRef| -> String {
            match doc.resolve(&Object::Ref(r)) {
                Object::Dict(d) => d
                    .get("Name")
                    .map(|n| doc.resolve(n))
                    .and_then(|n| n.as_str_bytes().map(text_string))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("Layer {}", r.num)),
                _ => format!("Layer {}", r.num),
            }
        };

        let mut items = Vec::new();
        let mut seen = HashSet::default();

        // Walk ISO 32000-1 §8.11.4.3 /Order array (supports nested groups & string labels)
        if let Some(Object::Array(order)) = d_dict.as_ref().and_then(|d| d.get("Order")).map(|o| doc.resolve(o)) {
            fn walk(
                doc: &Document,
                arr: &[Object],
                level: usize,
                layers: &Layers,
                locked: &HashSet<ObjRef>,
                ocg_name: &dyn Fn(ObjRef) -> String,
                out: &mut Vec<LayerItem>,
                seen: &mut HashSet<ObjRef>,
                depth: u32,
            ) {
                if depth > 16 {
                    return;
                }
                let mut i = 0;
                while i < arr.len() {
                    let obj = &arr[i];
                    if let Some(r) = obj.as_ref() {
                        if matches!(doc.resolve(obj), Object::Dict(_)) {
                            seen.insert(r);
                            out.push(LayerItem {
                                id: Some(r),
                                name: ocg_name(r),
                                level,
                                visible: layers.on(r),
                                locked: locked.contains(&r),
                            });
                            // Per spec: an array immediately following an OCG ref nests under it
                            if let Some(next) = arr.get(i + 1) {
                                if let Object::Array(sub) = doc.resolve(next) {
                                    walk(doc, &sub, level + 1, layers, locked, ocg_name, out, seen, depth + 1);
                                    i += 2;
                                    continue;
                                }
                            }
                        }
                    } else if let Some(label_bytes) = doc.resolve(obj).as_str_bytes() {
                        let label = text_string(label_bytes);
                        out.push(LayerItem {
                            id: None,
                            name: if label.trim().is_empty() { "Group".into() } else { label },
                            level,
                            visible: true,
                            locked: false,
                        });
                        if let Some(next) = arr.get(i + 1) {
                            if let Object::Array(sub) = doc.resolve(next) {
                                walk(doc, &sub, level + 1, layers, locked, ocg_name, out, seen, depth + 1);
                                i += 2;
                                continue;
                            }
                        }
                    } else if let Object::Array(sub) = doc.resolve(obj) {
                        if let Some(first) = sub.first() {
                            let resolved_first = doc.resolve(first);
                            if let Some(label_bytes) = resolved_first.as_str_bytes() {
                                let label = text_string(label_bytes);
                                out.push(LayerItem {
                                    id: None,
                                    name: if label.trim().is_empty() { "Group".into() } else { label },
                                    level,
                                    visible: true,
                                    locked: false,
                                });
                                walk(doc, &sub[1..], level + 1, layers, locked, ocg_name, out, seen, depth + 1);
                            } else {
                                walk(doc, &sub, level + 1, layers, locked, ocg_name, out, seen, depth + 1);
                            }
                        }
                    }
                    i += 1;
                }
            }
            walk(doc, &order, 0, &default_layers, &locked, &ocg_name, &mut items, &mut seen, 0);
        }

        // Fallback to /OCGs list if /Order was missing or yielded no toggleable layers
        if items.iter().all(|it| it.id.is_none()) {
            items.clear();
            if let Some(Object::Array(ocgs)) = props.get("OCGs").map(|o| doc.resolve(o)) {
                for obj in ocgs.iter() {
                    if let Some(r) = obj.as_ref() {
                        if seen.insert(r) {
                            items.push(LayerItem {
                                id: Some(r),
                                name: ocg_name(r),
                                level: 0,
                                visible: default_layers.on(r),
                                locked: locked.contains(&r),
                            });
                        }
                    }
                }
            }
        }
        items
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

    pub fn on(&self, r: ObjRef) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{Cancel, Renderer};

    #[test]
    fn lists_and_toggles_optional_content_layers() {
        let doc = Document::from_bytes(
            b"%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [5 0 R 6 0 R] /D << /Order [(Map) [5 0 R 6 0 R]] /OFF [6 0 R] >> >> >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /MediaBox [0 0 8 8] /Resources << /Properties << /L1 5 0 R /L2 6 0 R >> >> /Contents 4 0 R >> endobj
4 0 obj << /Length 82 >> stream
/OC /L1 BDC 1 0 0 rg 0 0 8 8 re f EMC
/OC /L2 BDC 0 0 1 rg 0 0 8 8 re f EMC
endstream endobj
5 0 obj << /Type /OCG /Name (Roads) >> endobj
6 0 obj << /Type /OCG /Name (Orthoimage) >> endobj"
                .to_vec(),
        )
        .unwrap();
        let list = Layers::list(&doc);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].id, None);
        assert_eq!(list[0].name, "Map");
        assert_eq!((list[1].name.as_str(), list[1].level, list[1].visible), ("Roads", 1, true));
        assert_eq!((list[2].name.as_str(), list[2].level, list[2].visible), ("Orthoimage", 1, false));

        let page = doc.pages.page(&doc, 0).unwrap();
        let r = Renderer::new(doc);
        // Default: Roads (red) ON, Orthoimage (blue) OFF -> red pixel
        let img1 = r.render(&page, 4, 4, &Cancel::default()).unwrap();
        assert_eq!(&img1.pixmap.data()[..4], &[255, 0, 0, 255]);

        // Toggle Orthoimage ON -> blue paints over red
        r.set_layers([(list[1].id.unwrap(), true), (list[2].id.unwrap(), true)]);
        let img2 = r.render(&page, 4, 4, &Cancel::default()).unwrap();
        assert_eq!(&img2.pixmap.data()[..4], &[0, 0, 255, 255]);

        // Toggle both OFF -> white background
        r.set_layers([(list[1].id.unwrap(), false), (list[2].id.unwrap(), false)]);
        let img3 = r.render(&page, 4, 4, &Cancel::default()).unwrap();
        assert_eq!(&img3.pixmap.data()[..4], &[255, 255, 255, 255]);
    }
}
