#!/bin/bash
# Run the corpeti arena adapter over the generated pdf-arena files.
# usage: bench/arena.sh PDF_DIR OUT_DIR [LIMIT_S] [names...]
D=${1:?pdf dir}; O=${2:?out dir}; LIM=${3:-120}; shift 3
EXE=$(dirname "$0")/../target/release/corpeti
names=${@:-fractal gigapixel abismo malla infinito babel oraculo guiones ovillo}
mkdir -p "$O"
for n in $names; do
  pages=1
  [ "$n" = infinito ] && pages="1 500000 999999"
  [ "$n" = babel ] && pages="1 2"
  /usr/bin/time -f "%e s wall  %U+%S cpu  %M KB rss" timeout $LIM "$EXE" arena "$D/singularidad_$n.pdf" 1000 "$O/$n" $pages 2>"$O/$n.time" >"$O/$n.jsonl"
  code=$?
  echo "== $n (exit $code): $(tail -1 "$O/$n.time")"
  grep -v motor "$O/$n.jsonl" | sed 's/^/   /'
done
