# Corpeti and PDF Arena

> Out of date: timings and the list of readers are from before the speed work
> of December 2026. Current state: `LIMITS.md`.

Local measurements on 2026-12-18 use a Ryzen AI 9 365 running Linux. The [published results](https://github.com/devruso-php-caca/pdf-arena/blob/62d975a5dd4106626d242e57cad48dfeb75914e3/docs/datos.js) were updated on 2026-12-17 and use an Apple M1 Pro with 32 GB. Hardware and operating systems differ, so the figures indicate where to investigate and do not establish an official ranking.

Both runs use seed `860008013`, a 1,000 px long side and a fresh process for every page. The local generator produced different byte sizes for eight of the nine files. Corpeti values are medians of three release runs per session. The Arena columns use the published values for the fastest reader with a valid result on that row. Arena has not judged Corpeti.

## Time to first rendered page

Times in milliseconds include the reader's open and page operations. They exclude application startup and writing the output file. Infinito opens separately for each jump. The median of the sum can differ from the sum of the medians.

| Test | Open | Render | Corpeti total | Arena total | Arena reader | Corpeti / Arena |
|---|---:|---:|---:|---:|---:|---:|
| Fractal | 0.100 | 107.83 | 107.92 | 26.83 | kret | 4.02× |
| Gigapixel | 0.114 | 2,163.51 | 2,163.63 | 3,033.56 | kret | 0.71× |
| Abismo | 0.113 | 1,688.22 | 1,688.34 | 615.84 | kret | 2.74× |
| Malla | 0.086 | 2,513.01 | 2,513.09 | 381.91 | Quijote | 6.58× |
| Infinito p1 | 29.892 | 56.54 | 85.85 | 52.23 | kret | 1.64× |
| Infinito p982,335 | 28.984 | 310.22 | 338.35 | 218.69 | kret | 1.55× |
| Infinito p999,999 | 26.958 | 280.55 | 307.52 | 194.66 | kret | 1.58× |
| Babel p1 | 0.087 | 21.66 | 21.75 | 3.67 | Quijote | 5.93× |
| Babel p2 | 0.089 | 114.01 | 114.10 | 24.80 | kret | 4.60× |
| Oráculo | 0.094 | 245.05 | 245.13 | 69.68 | kret | 3.52× |
| Guiones | 0.109 | 76.24 | 76.35 | 2.97 | Quijote | 25.72× |
| Ovillo | 0.077 | 314.71 | 314.79 | 90.48 | kret | 3.48× |

A ratio below 1 means a lower local time. kret refers to kret-pdf-engine.

## Resources for the same sessions

CPU seconds include user and system time across threads. Peak resident memory is in MiB. Both cover the process through output. The reference reader is the same one as in the time table, so its CPU and memory figures may exceed the lowest values in the field.

| Test | Arena reader | Corpeti CPU (s) | Arena CPU (s) | Corpeti MiB | Arena MiB |
|---|---:|---:|---:|---:|---:|
| Fractal | kret | 0.281 | 0.090 | 32.5 | 66.6 |
| Gigapixel | kret | 38.398 | 16.617 | 297.7 | 201.9 |
| Abismo | kret | 4.468 | 0.907 | 270.4 | 38.6 |
| Malla | Quijote | 2.514 | 1.822 | 131.6 | 143.6 |
| Infinito p1 | kret | 0.376 | 0.178 | 110.0 | 88.8 |
| Infinito p982,335 | kret | 2.488 | 1.005 | 218.6 | 96.4 |
| Infinito p999,999 | kret | 2.420 | 0.963 | 218.0 | 91.8 |
| Babel p1 | Quijote | 0.026 | 0.013 | 56.1 | 14.3 |
| Babel p2 | kret | 0.120 | 0.142 | 73.0 | 23.4 |
| Oráculo | kret | 3.373 | 0.411 | 41.3 | 39.8 |
| Guiones | Quijote | 0.080 | 0.015 | 11.4 | 12.2 |
| Ovillo | kret | 3.159 | 0.438 | 48.9 | 63.7 |

## Rendering accuracy

Mean absolute RGB channel error on a 0–255 scale, lower is better. These five pages have [independent numerical references](https://github.com/devruso-php-caca/pdf-arena/blob/62d975a5dd4106626d242e57cad48dfeb75914e3/medir/referencia.py). Completion alone cannot establish accuracy for the other seven.

| Test | Corpeti | kret | Quijote | LaminaPDF |
|---|---:|---:|---:|---:|
| Babel p1 | 8.308 | 0.049 | 0.000 | 6.613 |
| Babel p2 | 7.059 | 0.067 | 0.000 | 6.175 |
| Oráculo | 0.036 | 0.037 | 0.016 | 0.159 |
| Guiones | 2.831 | 0.000 | 0.000 | 5.996 |
| Ovillo | 0.782 | 0.607 | 0.609 | 6.672 |

## All 14 measured Arena readers

Open plus render in milliseconds. A dash means the Arena recorded no valid result within the limits. The [published methodology](https://github.com/devruso-php-caca/pdf-arena#mediciones-de-referencia) describes timeouts, memory limits and the adapters.

| Test | Corpeti | kret | Quijote | LaminaPDF | Churro | MuPDF | SumatraPDF | Puntillista |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Fractal | 107.92 | 26.83 | 114.02 | 1,853.73 | — | — | — | — |
| Gigapixel | 2,163.63 | 3,033.56 | 5,271.42 | 6,207.40 | 13,553.29 | 29,250.63 | 31,292.75 | 18,638.17 |
| Abismo | 1,688.34 | 615.84 | 974.37 | 3,210.50 | 15,084.66 | 11,566.99 | 17,794.21 | 10,919.37 |
| Malla | 2,513.09 | 418.09 | 381.91 | 1,137.02 | 4,226.64 | 10,798.85 | 26,265.71 | 10,617.78 |
| Infinito p1 | 85.85 | 52.23 | 144.44 | 2,411.95 | 5,557.23 | 43,374.51 | — | 40,815.91 |
| Infinito p982,335 | 338.35 | 218.69 | 497.54 | 1,946.30 | 12,483.06 | 219,174.01 | — | 218,424.17 |
| Infinito p999,999 | 307.52 | 194.66 | 414.69 | 1,879.02 | 11,364.78 | 221,185.51 | — | 223,768.51 |
| Babel p1 | 21.75 | 16.79 | 3.67 | 7.34 | 267.73 | — | — | — |
| Babel p2 | 114.10 | 24.80 | 54.12 | 84.85 | 663.84 | — | — | — |
| Oráculo | 245.13 | 69.68 | 112.96 | 4,869.22 | 3,710.27 | 37,650.93 | 37,040.54 | 37,358.43 |
| Guiones | 76.35 | 14.97 | 2.97 | 11.26 | 1,135.46 | — | — | — |
| Ovillo | 314.79 | 90.48 | 168.25 | 1,113.02 | 11,669.22 | 224,951.04 | 225,006.41 | 221,718.17 |

| Test | Corpeti | PDFium | pdf.js | PDFKit | Poppler | Ghostscript | Xpdf | Sioyek |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Fractal | 107.92 | — | — | — | — | — | — | — |
| Gigapixel | 2,163.63 | — | — | 19,485.56 | — | 30,427.00 | 52,314.55 | 33,527.26 |
| Abismo | 1,688.34 | — | 102,443.98 | 7,759.83 | 20,419.74 | — | — | 13,742.79 |
| Malla | 2,513.09 | 5,192.57 | 38,920.35 | 15,438.28 | — | 97,006.00 | — | 10,472.76 |
| Infinito p1 | 85.85 | 3,428.97 | — | 3,411.56 | 23,542.62 | 10,700.00 | — | — |
| Infinito p982,335 | 338.35 | — | — | — | — | — | — | — |
| Infinito p999,999 | 307.52 | — | — | — | — | — | — | — |
| Babel p1 | 21.75 | — | — | — | — | 17.00 | — | — |
| Babel p2 | 114.10 | — | — | — | — | — | — | — |
| Oráculo | 245.13 | — | — | — | — | — | — | — |
| Guiones | 76.35 | — | — | — | — | 179.00 | 138.87 | — |
| Ovillo | 314.79 | — | — | — | 62,873.37 | — | 280,507.91 | 197,209.92 |

## Changes on the same machine

The following comparison isolates the code changes. Both binaries ran on the same Ryzen with the same local files (seed `654458432`). The baseline is commit `537d94c`. Each number is the median of four processes per build, alternating which build ran first. Wall time includes startup and file output. The rendered pixels and page counts matched in every run.

| Case | Wall time before → after | CPU seconds before → after | Peak MiB before → after |
|---|---:|---:|---:|
| Infinito, pages 1, 500,000 and 999,999 together | 570 → 344 ms | 3.61 → 2.30 | 804 → 227 |
| Gigapixel | 2,575 → 2,191 ms | 49.12 → 39.78 | 623 → 299 |
| Abismo | 1,659 → 1,708 ms | 4.52 → 4.53 | 651 → 271 |

Opening Infinito fell from 53 ms to 23 ms. The first jump that built the deep page index fell from 417 ms to 245 ms. Abismo used 58% less peak memory at a cost of 3% more wall time.

## Repeating the local comparison

Build with `cargo build --release`. In the [Arena checkout](https://github.com/devruso-php-caca/pdf-arena/tree/62d975a5dd4106626d242e57cad48dfeb75914e3), generate the files with `python3 generar.py todos --semilla 860008013 --out "$PDF_DIR"`. For each page above, run a separate process three times with `/usr/bin/time -v target/release/corpeti arena "$PDF" 1000 "$PREFIX" "$PAGE"` from the Corpeti project. Use page 1 where no page is specified. The repository's `bench/arena.sh` instead tests multiple pages in one process and uses a different middle page.

For comparisons between builds on this machine, `python3 bench/ab.py "$OLD_BINARY" target/release/corpeti "$PDF" 1 982335 999999` alternates the order, reports medians and checks the page count and rendered bytes. This example measures Infinito navigation within one process.
