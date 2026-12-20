#!/bin/bash
# Everything to run before a commit that touches reading or drawing, some 10
# minutes. Pictures are compared with ~/projects/corpeti-bench/work/corpeti_prev:
# copy target/release/corpeti of the last good commit there first.
# usage: bench/routine.sh [quick]     quick: leaves out the slowest three
cd "$(dirname "$0")/.." || exit 1
C=~/projects/corpeti-bench
say() { echo; echo "== $*"; }
say build
cargo build --release --workspace 2>&1 | grep -E "^error" -A9 && exit 1
cargo build --release --examples 2>&1 | grep -E "^error" -A9 && exit 1
cargo build --profile fast --workspace 2>&1 | grep -E "^error" -A9 && exit 1
say "tests: no failures"
cargo test --profile fast -p corpeti-core -p corpeti-viewer 2>&1 | grep -E "panicked|^test result"
say "known answers: babel 2.421 2.149, oraculo 0.036, guiones 2.780, ovillo 0.663, sys_set 3.241, blend 2.5 0"
bench/check.sh
say "pictures against the last good build: what differs has to be explained"
python3 -I bench/tools/pictures.py
say "arena v2: 33 bien; 18 and 150 aguanta"
python3 bench/arena_v2.py conf
python3 bench/arena_v2.py hostil | tail -1
[ "$1" = quick ] && exit
say "the same on one core as on all: 0 wrong"
python3 bench/few_cores.py target/release/corpeti | tail -1
say "the same whatever was drawn before: 0 wrong"
find $C/corpus/pdfjs/test/pdfs -name "*.pdf" -print0 | sort -z | xargs -0 -n 600 target/release/examples/same 300 12
say "the portable half"
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo test --profile fast --target-dir $C/work/v3 -p corpeti-core 2>&1 | grep -E "panicked|^test result"
