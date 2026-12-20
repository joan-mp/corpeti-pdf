R=__import__('os').path.expanduser('~/projects/corpeti-pdf/crates/core/src/inflate.rs')
s=open(R).read()
def r(a,b):
    global s
    assert s.count(a)==1,a[:80]; s=s.replace(a,b)
r("            match self.rx.as_ref().and_then(|r| r.recv().ok()).and_then(|f| f.recv().ok()) {","            let t = std::time::Instant::now();\n            let a = self.rx.as_ref().and_then(|r| r.recv().ok());\n            N[0].fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);\n            let t = std::time::Instant::now();\n            let b = a.and_then(|f| f.recv().ok());\n            N[1].fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);\n            match b {")
r("impl Read for ParallelInflate {","static N: [std::sync::atomic::AtomicU64; 9] = [const { std::sync::atomic::AtomicU64::new(0) }; 9];\nimpl Read for ParallelInflate {")
r("impl Drop for ParallelInflate {\n    fn drop(&mut self) {\n","impl Drop for ParallelInflate {\n    fn drop(&mut self) {\n        let m: Vec<u64> = N.iter().map(|n| n.load(Ordering::Relaxed)).collect();\n        eprintln!(\"wait for chunk {} ms, for its markers {}, resolve all {}, decode all {} | marked {} MB, blocks with marks {} of {}, marks {} k\", m[0]/1000000, m[1]/1000000, m[3]/1000000, m[4]/1000000, m[5]>>20, m[6], m[7], m[8]/1000);\n")
r("                        c.resolve(&w);","                        let t = std::time::Instant::now();\n                        c.resolve(&w);\n                        N[3].fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);")
r("                            decode_chunk(data, i == 0, nominal(i), stop_of(i), cancel, scratch)\n","                            let t = std::time::Instant::now();\n                            let r = decode_chunk(data, i == 0, nominal(i), stop_of(i), cancel, scratch);\n                            N[4].fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);\n                            r\n")
open(R,'w').write(s)
