# Corpeti and PDF Arena

Round of 2026-12-19 of [PDF Arena](https://github.com/devruso-php-caca/pdf-arena)
(commit `9253948`, seed `836952754`, 23 readers on an Apple M1 Pro), against
Corpeti on 2026-12-20 on a Ryzen AI 9 365 with Linux. The files come from the
arena's generator with the same seed, but are not the same byte for byte
(other versions of zlib and numpy). The machines differ, by some 5-15% in
general benchmarks, so leads or lags of that size say nothing. Corpeti is not
part of the arena, and nobody there has judged its pictures.

Milliseconds to open and draw one page, 1,000 pixels, in a new process; for
Corpeti the median of five. "Best" is the fastest reader with a valid picture.
"Off" is the mean difference to the computed answer, of 255, where there is one.

| Page | Corpeti | Place | Best | Ratio | CPU s, ours / its | MB, ours / its | Off, ours / its |
|---|---:|---:|---|---:|---:|---:|---:|
| fractal  | 33.5 | 6 of 9 | kret-pdf-engine 18.8 | 1.78 | 0.24 / 0.06 | 44 / 24 | - / - |
| gigapixel  | 1,607.7 | 1 of 18 | Quijote 2 1,641.1 | 0.98 | 27.60 / 10.55 | 430 / 103 | - / - |
| abismo  | 800.1 | 5 of 18 | Galgo 369.7 | 2.16 | 5.28 / 2.28 | 416 / 365 | - / - |
| malla  | 170.9 | 1 of 20 | kret-pdf-engine 188.3 | 0.91 | 2.14 / 0.99 | 183 / 108 | - / - |
| infinito  | 33.1 | 4 of 17 | Quijote 2 29.6 | 1.12 | 0.26 / 0.13 | 152 / 85 | - / - |
| infinito 982335 | 168.0 | 3 of 13 | Quijote 2 125.8 | 1.34 | 1.77 / 0.69 | 219 / 149 | - / - |
| infinito 999999 | 172.0 | 4 of 13 | Quijote 2 120.6 | 1.43 | 1.75 / 0.69 | 220 / 148 | - / - |
| babel  | 4.4 | 2 of 11 | Quijote 2 2.8 | 1.57 | 0.01 / 0.01 | 15 / 15 | 2.415 / 0.0 |
| babel 2 | 20.0 | 3 of 10 | Galgo 12.8 | 1.56 | 0.17 / 0.07 | 93 / 22 | 2.151 / 1.798 |
| oraculo  | 41.4 | 1 of 14 | Quijote 2 50.4 | 0.82 | 0.38 / 0.29 | 49 / 29 | 0.036 / 0.016 |
| firmamento  | 91.8 | 1 of 8 | kret-pdf-engine 143.6 | 0.64 | 1.27 / 0.85 | 55 / 26 | 0.012 / 0.012 |
| enigma  | 693.5 | 1 of 6 | kret-pdf-engine 1,797.7 | 0.39 | 12.04 / 10.60 | 127 / 89 | 0.000 / 0.0 |
| guiones  | 5.2 | 5 of 12 | Quijote 2 1.7 | 3.06 | 0.04 / 0.01 | 16 / 11 | 2.780 / 0.0 |
| ovillo  | 169.5 | 1 of 16 | Galgo 257.4 | 0.66 | 2.02 / 1.77 | 111 / 130 | 0.663 / 14.775 |
| cebolla  | 1,569.1 | 2 of 11 | kret-pdf-engine 1,109.3 | 1.41 | 16.45 / 1.24 | 183 / 94 | 0.617 / 1.162 |

Corpeti finishes all 15 pages, as do kret-pdf-engine, centollo, LaminaPDF and
PDFinitivo. Seven pages have no computed answer: they look like those of the
other readers.

## Again

    git -C ~/projects/corpeti-bench/pdf-arena show REV:generar.py > generar.py
    python3 generar.py todos --semilla 836952754 --out DIR
    target/release/corpeti arena DIR/singularidad_X.pdf 1000 PREFIX PAGE

Answers come from `medir/referencia.py` there. Never fit anything to a seed or
to how these files are written: each round has others.
