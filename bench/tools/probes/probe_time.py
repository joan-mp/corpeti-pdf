R=__import__('os').path.expanduser('~/projects/corpeti-pdf/crates/core/src/')
def edit(p,subs):
    s=open(R+p).read()
    for a,b in subs:
        assert s.count(a)==1,(p,s.count(a),a[:90]); s=s.replace(a,b)
    open(R+p,'w').write(s)
edit('content.rs',[
("pub type Pieces =","""pub fn now() -> f64 {
    static T: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    T.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1e3
}
pub static LEX: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static FORK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static FORKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static GATHER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub type Pieces ="""),
("            let l = Lexed::new(text);\n","            let t = now();\n            let l = Lexed::new(text);\n            LEX.fetch_add(((now() - t) * 1e3) as u64, std::sync::atomic::Ordering::Relaxed);\n"),
("        let mut rest = Vec::new();\n        loop {\n","        let mut rest = Vec::new();\n        let (mut tr, mut tc, mut ts, mut n) = (0f64, 0f64, 0f64, 0);\n        loop {\n            let t = now();\n"),
("            if full {\n                match cut(&text) {","            tr += now() - t;\n            let t = now();\n            if full {\n                match cut(&text) {"),
("            if tx.send(slot).is_err() || work_tx.send((text, done)).is_err() || !full {\n","            tc += now() - t;\n            let t = now();\n            let bad = tx.send(slot).is_err();\n            ts += now() - t;\n            let t = now();\n            let bad = bad || work_tx.send((text, done)).is_err();\n            tw += now() - t;\n            n += 1;\n            if !full || n % 200 == 0 { eprintln!(\"[cutter] at {:.0}: {n} pieces, read {tr:.0} cut {tc:.0} waits for main {ts:.0}, for lexers {tw:.0}\", now()); }\n            if bad || !full {\n"),
("    #[cold]\n    fn load_next(&mut self) -> Option<()> {\n","""    #[cold]
    fn load_next(&mut self) -> Option<()> {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static W: AtomicU64 = AtomicU64::new(0);
        static N: AtomicU64 = AtomicU64::new(0);
        struct Q(f64, bool);
        impl Drop for Q { fn drop(&mut self) { if self.1 { W.fetch_add(((now() - self.0) * 1e3) as u64, Relaxed); if N.fetch_add(1, Relaxed) % 200 == 0 { eprintln!("[main] at {:.0}: waited {} ms, lexing so far {} ms, parts {} in {} ms, gather {} ms", now(), W.load(Relaxed) / 1000, LEX.load(Relaxed) / 1000, FORKS.load(Relaxed), FORK.load(Relaxed) / 1000, GATHER.load(Relaxed) / 1000); } } } }
        let _q = Q(now(), matches!(&self.from, Batches::Sent(_, r) if r.is_empty()));
"""),
])
s=open(R+'content.rs').read(); s=s.replace("let (mut tr, mut tc, mut ts, mut n) = (0f64, 0f64, 0f64, 0);","let (mut tr, mut tc, mut ts, mut tw, mut n) = (0f64, 0f64, 0f64, 0f64, 0);"); open(R+'content.rs','w').write(s)
edit('render/interp.rs',[("        begun_with.iter().for_each(|id| drop(self.ahead.remove(id)));\n        // Unbal","        if self.depth == 0 && !self.apart { eprintln!(\"[main] all read at {:.0}\", crate::content::now()); }\n        begun_with.iter().for_each(|id| drop(self.ahead.remove(id)));\n        // Unbal")])
edit('render/fork.rs',[("        let r = catch_unwind(AssertUnwindSafe(|| start.draw(None).into_record()));\n        WITHIN","        let t = crate::content::now();\n        let r = catch_unwind(AssertUnwindSafe(|| start.draw(None).into_record()));\n        crate::content::FORK.fetch_add(((crate::content::now() - t) * 1e3) as u64, Relaxed);\n        crate::content::FORKS.fetch_add(1, Relaxed);\n        WITHIN")])
