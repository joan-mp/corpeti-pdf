#!/usr/bin/env python3
"""Alternate two release builds on the same PDF and check every rendered byte.

Example: python3 bench/ab.py /tmp/baseline target/release/corpeti book.pdf 1 50 99
Requires GNU time. Each process opens once and renders the page list in order.
"""
import argparse
import hashlib
import json
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time


def measure(binary, args):
    with tempfile.TemporaryDirectory() as work:
        prefix = Path(work) / "render"
        usage = Path(work) / "usage"
        command = [
            "/usr/bin/time", "-f", "%U %S %M", "-o", usage,
            binary.resolve(), "arena", args.pdf, str(args.side), prefix, *map(str, args.pages),
        ]
        start = time.perf_counter()
        result = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True)
        wall = time.perf_counter() - start
        user, system, rss = map(float, usage.read_text().split())
        rows = [json.loads(line) for line in result.stdout.splitlines()]
        for row in rows:
            if "error" in row:
                raise RuntimeError(f"{binary}: {row}")
        opened, = [r for r in rows if r["paso"] == "abrir"]
        pages = [r for r in rows if r["paso"] == "pagina"]
        if [r["n"] for r in pages] != args.pages:
            raise RuntimeError(f"{binary} did not return the requested pages")
        hashes = []
        for page in pages:
            path = Path(f"{prefix}_p{page['n']}.ppm")
            with path.open("rb") as f:
                hashes.append(hashlib.file_digest(f, "sha256").digest())
        timings = [wall, user + system, rss / 1024, opened["s"], *(r["s"] for r in pages)]
        return timings, (opened["paginas"], hashes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("pdf", type=Path)
    parser.add_argument("pages", type=int, nargs="*", default=[1])
    parser.add_argument("--side", type=int, default=1000)
    parser.add_argument("--runs", type=int, default=4, help="runs per binary")
    args = parser.parse_args()
    if args.runs < 1 or args.side < 1 or len(set(args.pages)) != len(args.pages):
        parser.error("use positive runs and side, and distinct page numbers")
    samples = [[], []]
    expected = None
    for i in range(args.runs):
        for j in (i % 2, 1 - i % 2):
            binary = (args.baseline, args.candidate)[j]
            timings, output = measure(binary, args)
            if expected is None:
                expected = output
            if output != expected:
                raise RuntimeError(f"page count or rendered pixels changed on run {i + 1} of {binary}")
            samples[j].append(timings)
    print(f"{args.pdf.name}  {args.runs} runs each, identical page counts and pixels")
    print(f"{'median':>16} {'baseline':>12} {'candidate':>12}")
    labels = ["wall (s)", "CPU (s)", "peak RSS (MiB)", "open (s)", *(f"p{n} (s)" for n in args.pages)]
    for label, a, b in zip(labels, zip(*samples[0]), zip(*samples[1])):
        print(f"{label:>16} {median(a):12.6f} {median(b):12.6f}")


if __name__ == "__main__":
    main()
