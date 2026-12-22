#!/usr/bin/env python3
"""Reading sessions in the app itself: opening, scrolling, jumping, zooming,
panning and memory, on long, large and heavy files.

    session.py                 all files, next to the recorded results
    session.py NAME... FILE... only these; any PDF will do
    session.py --save          record the results in session_results.json
    session.py --runs 3        medians of three (default 1; 45 s a file each)

BIN is the viewer (default target/release/corpeti-pdf). What it does is in
crates/viewer/src/session.rs. Nothing else should run meanwhile. The files
stay out of the repository; those that are missing are left out.
"""
import json, os, statistics, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
DATA = os.path.expanduser("~/projects/corpeti-bench/")
BIN = os.environ.get("BIN", os.path.join(HERE, "../target/release/corpeti-pdf"))
OUT = os.path.join(HERE, "session_results.json")
SIZE = os.environ.get("SIZE", "2880x1800@2")
FILES = {
    "book": "corpus/pdfjs/test/pdfs/freeculture.pdf",           # 352 pages
    "pages_1000": "arena-v2/out/singularidad_pergamino.pdf",    # drawn by the arena
    "pages_million": "arena-round/singularidad_infinito.pdf",   # 333 MB
    "damaged_2gb": "synth/synth_broken.pdf",                    # 2,048 pages, no valid index
    "picture_2gb": "arena-round/singularidad_gigapixel.pdf",    # one page, 2.7 GB
    "map_vector": "maps/geology_fraser/geology_fraser.pdf",
    "map_photo": "maps/topo_manhattan/topo_manhattan.pdf",
}
# Name, where it is in the output, below which a difference is no matter.
ROWS = [
    ("open: first picture, ms", "open first_ms", 5),
    ("open: sharp, ms", "open sharp_ms", 5),
    ("scroll: frame, worst of 95%, ms", "scroll frame_ms p95", 2),
    ("scroll: longest frame, ms", "scroll frame_ms worst", 8),
    ("scroll: late frames", "scroll late", 3),
    ("scroll: blank, % of the pages", "scroll blank", 1),
    ("jump: sharp, ms", "jump sharp_ms median", 5),
    ("jump: slowest, ms", "jump sharp_ms worst", 15),
    ("20 jumps in a hurry: last sharp, ms", "hurry sharp_ms", 15),
    ("zoom in: sharp after a step, ms", "zoom_in sharp_ms median", 10),
    ("zoom in: slowest step, ms", "zoom_in sharp_ms worst", 20),
    ("zoom out: sharp after a step, ms", "zoom_out sharp_ms median", 10),
    ("pinch: frame, worst of 95%, ms", "pinch frame_ms p95", 2),
    ("pinch: late frames", "pinch late", 3),
    ("pinch: sharp after it, ms", "pinch sharp_ms", 15),
    ("pan at 4x: frame, worst of 95%, ms", "pan frame_ms p95", 2),
    ("pan at 4x: late frames", "pan late", 3),
    ("pan at 4x: blank, % of the pages", "pan blank", 1),
    ("pan at 4x: blurry, % of the pages", "pan blurry", 2),
    ("memory after opening, MB", "memory rest_mb 0", 10),
    ("memory after a session, MB", "memory rest_mb 1", 20),
    ("memory after a second one, MB", "memory rest_mb 2", 20),
    ("most memory, MB", "memory peak_mb", 40),
]


def get(d, path):
    for k in path.split():
        d = d[int(k)] if isinstance(d, list) else d.get(k)
        if d is None:
            return None
    return d * 100 if path.split()[-1] in ("blank", "blurry") else d


def main():
    args, save, runs = sys.argv[1:], False, 1
    if "--save" in args:
        args.remove("--save"); save = True
    if "--runs" in args:
        i = args.index("--runs"); runs = int(args[i + 1]); del args[i:i + 2]
    files = {k: DATA + v for k, v in FILES.items() if not args or k in args}
    files.update({os.path.basename(a): a for a in args if a not in FILES})
    old = json.load(open(OUT)) if os.path.exists(OUT) else {}
    known = old.get("files", {}) if old.get("size") == SIZE else {}
    new = {}
    for name, path in files.items():
        if not os.path.exists(path):
            print(f"\n{name}: {path} is missing")
            continue
        got = []
        for _ in range(runs):
            r = subprocess.run([BIN, "--session", SIZE, path], capture_output=True, text=True, timeout=1800)
            if r.returncode or not r.stdout.strip():
                print(f"\n{name}: FAILED ({r.returncode}) {r.stderr.strip()[-300:]}")
                break
            got.append(json.loads(r.stdout.strip().splitlines()[-1]))
        if len(got) < runs:
            continue
        new[name] = {"pages": got[0]["pages"], "mb": round(os.path.getsize(path) / 1e6, 1)}
        print(f"\n{name}: {new[name]['pages']} pages, {new[name]['mb']} MB{'':14}{'now':>9} {'recorded':>9}")
        for label, where, least in ROWS:
            v = [get(g, where) for g in got]
            if None in v:
                continue
            v = round(statistics.median(v), 2)
            new[name][where] = v
            was = known.get(name, {}).get(where)
            note = ""
            if was is not None and abs(v - was) > max(least, 0.25 * was):
                note = "  WORSE" if v > was else "  better"
            print(f"  {label:38}{v:9.1f} {'' if was is None else format(was, '9.1f')}{note}", flush=True)
    if save:
        # What was not run stays as it was.
        json.dump({"size": SIZE, "files": {**known, **new}}, open(OUT, "w"), indent=1)
        print("\nrecorded in", OUT)


if __name__ == "__main__":
    main()
