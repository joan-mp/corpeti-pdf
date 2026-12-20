exec(open(__import__('os').path.expanduser('~/projects/corpeti-pdf/bench/tools/probes/probe_time.py')).read())
edit('render/surface.rs',[
("""        while self.busy.len() >= AHEAD ||""","""        let t = crate::content::now();
        let busy0 = self.busy.len();
        while self.busy.len() >= AHEAD ||"""),
("        let mut w = std::mem::replace(&mut self.waiting, std::mem::take(&mut self.spare));\n        // Clips that","        if self.size.0 >= 1000 { eprintln!(\"[send] at {:.0}: blocked {:.1} ms with {busy0} in the queue; {} items, {} paths, {} px, {} masks\", crate::content::now(), crate::content::now() - t, self.waiting.items.len(), self.waiting.paths.len(), self.waiting.pixels, self.waiting.masks.len()); }\n        let mut w = std::mem::replace(&mut self.waiting, std::mem::take(&mut self.spare));\n        // Clips that"),
("            w.paint(&mut pix, lines);\n            busy","            let t = crate::content::now();\n            w.paint(&mut pix, lines);\n            if pix.width() >= 1000 { eprintln!(\"[paint] {:.0} to {:.0}\", t, crate::content::now()); }\n            busy"),
("                    let Some(r) = d.take() else {","                    let t = crate::content::now();\n                    let r = d.take();\n                    crate::content::GATHER.fetch_add(((crate::content::now() - t) * 1e3) as u64, std::sync::atomic::Ordering::Relaxed);\n                    let Some(r) = r else {"),
])
s=open(R+'render/surface.rs').read()
assert s.count("let lines = w.lines();")==2
s=s.replace("let lines = w.lines();","let t = crate::content::now(); let lines = w.lines(); if w.items.len() > 1000 { eprintln!(\"[lines] {:.0} to {:.0}\", t, crate::content::now()); }")
open(R+'render/surface.rs','w').write(s)
