#!/bin/bash
# All correctness checks at once (about 20 s). Before installing, also run
# few_cores.py without files (two minutes). Not for timing: they overlap.
# usage: bench/check.sh [binary] [workdir]
cd "$(dirname "$0")/.." || exit 1
BIN=$(realpath "${1:-target/fast/corpeti}"); W=${2:-$(mktemp -d)}; mkdir -p "$W"
D=~/projects/corpeti-bench/arena-out; REF=~/projects/corpeti-bench/pdf-arena/out/medidas
(for n in babel oraculo guiones ovillo; do
   [ $n = babel ] && p="1 2" || p=1
   "$BIN" arena "$D/singularidad_$n.pdf" 1000 "$W/$n" $p >/dev/null
 done; python3 bench/arena_diff.py "$W" "$REF") >"$W/1" 2>&1 &
(CORPETI="$BIN" python3 bench/compare.py "$W/cmp" $(cat bench/sys_set.txt) 2>/dev/null |
   awk '{s+=$1; n++} END {printf "sys_set       %.3f vs poppler over %d pages\n", s/n, n}') >"$W/2" &
(python3 bench/gen/validate_blend.py "$BIN" "$W/blend" | grep "  corpeti " | sed 's/^/blend (max error, failures)/') >"$W/3" &
(python3 bench/gen/validate_images.py "$BIN" "$W/images" 10 | grep corpeti) >"$W/4" &
python3 bench/few_cores.py "$BIN" $(ls ~/projects/corpeti-bench/maps/*/*.pdf) >"$W/5" 2>&1 &
wait; cat "$W"/[1-5]
