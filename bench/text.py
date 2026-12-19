#!/usr/bin/env python3
"""Compare the words we find on first pages with pdftotext's.

usage: text.py DIR [--bin corpeti] [--jobs N]
Lists the pages that share the fewest words with poppler, then totals."""
import argparse, collections, concurrent.futures as cf, glob, os, re, subprocess, unicodedata

a = argparse.ArgumentParser()
a.add_argument("dir"); a.add_argument("--bin", default="target/fast/corpeti"); a.add_argument("--jobs", type=int, default=10)
a = a.parse_args()

def words(b):
    t = unicodedata.normalize("NFKC", b.decode("utf-8", "replace"))
    return collections.Counter(re.findall(r"\w+", re.sub(r"-\n", "", t)))

def one(f):
    run = lambda *c: subprocess.run(c, capture_output=True, timeout=20)
    try:
        ours = run(a.bin, "text", f, "1")
        ref = run("pdftotext", "-f", "1", "-l", "1", f, "-")
    except subprocess.TimeoutExpired:
        return f, None, 0, 0, 0
    o, r = words(ours.stdout), words(ref.stdout)
    ms = re.search(rb"in ([\d.]+) ms", ours.stderr)
    return f, sum((o & r).values()), sum(o.values()), sum(r.values()), float(ms[1]) if ms else 0

with cf.ThreadPoolExecutor(a.jobs) as ex:
    rows = list(ex.map(one, sorted(glob.glob(os.path.join(a.dir, "*.pdf")))))
bad = [r for r in rows if r[1] is None or r[3] and r[1] < 0.8 * r[3]]
for f, both, n, m, ms in sorted(bad, key=lambda r: (r[1] or 0) - r[3])[:40]:
    print(f"{both} of {m} (ours {n}) {os.path.basename(f)}")
rows = [r for r in rows if r[1] is not None]
t = sorted(r[4] for r in rows)
print(f"{len(rows)} pages, {len(bad)} with under 80% of poppler's words; {sum(r[1] for r in rows)} shared, ours {sum(r[2] for r in rows)}, poppler {sum(r[3] for r in rows)}; median {t[len(t)//2]:.1f} ms, worst {t[-1]:.0f} ms")
