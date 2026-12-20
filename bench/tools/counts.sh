#!/bin/bash
# Cycles, instructions and stalled loads on one core, medians of 5.
# usage: counts.sh BINARY FILE SIZE
RAYON_NUM_THREADS=1 taskset -c 0 perf stat -r 5 -e cycles:u,instructions:u,ls_bad_status2.stli_other:u "$1" render "$2" 1 /dev/null "$3" 2>&1 >/dev/null | grep -E "cycles|instr|stli"
