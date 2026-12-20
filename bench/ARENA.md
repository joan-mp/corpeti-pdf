# Corpeti and PDF Arena

Version 2, as of 2026-12-20, of [PDF Arena](https://github.com/devruso-php-caca/pdf-arena)
(commit `e1f43df`, seed `836952754`, 24 readers on an Apple M1 Pro), against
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
| fractal  | 35.7 | 6 of 9 | kret-pdf-engine 18.8 | 1.90 | 0.25 / 0.06 | 44 / 24 | - / - |
| gigapixel  | 1,499.2 | 1 of 18 | Quijote 2 1,641.1 | 0.91 | 25.79 / 10.55 | 417 / 103 | - / - |
| abismo  | 753.7 | 4 of 18 | Galgo 369.7 | 2.04 | 5.09 / 2.28 | 419 / 365 | - / - |
| malla  | 162.4 | 1 of 20 | kret-pdf-engine 188.3 | 0.86 | 2.08 / 0.99 | 187 / 108 | - / - |
| infinito  | 34.7 | 3 of 17 | Quijote 2 29.6 | 1.17 | 0.27 / 0.13 | 151 / 85 | - / - |
| infinito 982335  | 158.5 | 3 of 13 | Quijote 2 125.8 | 1.26 | 1.76 / 0.69 | 217 / 149 | - / - |
| infinito 999999  | 161.1 | 4 of 13 | Quijote 2 120.6 | 1.34 | 1.74 / 0.69 | 219 / 148 | - / - |
| babel  | 4.2 | 2 of 11 | Quijote 2 2.8 | 1.50 | 0.01 / 0.01 | 15 / 15 | 2.415 / 0.0 |
| babel 2  | 19.2 | 3 of 10 | BoquitaPDF 9.9 | 1.94 | 0.18 / 0.06 | 89 / 11 | 2.151 / 1.938 |
| oraculo  | 39.1 | 1 of 14 | Quijote 2 50.4 | 0.78 | 0.38 / 0.29 | 50 / 29 | 0.036 / 0.016 |
| firmamento  | 92.1 | 1 of 8 | kret-pdf-engine 143.6 | 0.64 | 1.26 / 0.85 | 55 / 26 | 0.012 / 0.012 |
| enigma  | 699.9 | 1 of 7 | BoquitaPDF 796.1 | 0.88 | 12.02 / 5.58 | 127 / 53 | 0.000 / 0.0 |
| guiones  | 4.2 | 3 of 12 | Quijote 2 1.7 | 2.47 | 0.02 / 0.01 | 15 / 11 | 2.780 / 0.0 |
| ovillo  | 166.1 | 1 of 16 | Galgo 257.4 | 0.65 | 1.98 / 1.77 | 110 / 130 | 0.663 / 14.775 |
| cebolla  | 441.2 | 1 of 11 | centollo-pdf 685.1 | 0.64 | 5.26 / 2.40 | 191 / 100 | 0.637 / 0.069 |

Corpeti finishes all 15 pages, as do kret-pdf-engine, centollo, LaminaPDF and
PDFinitivo. Seven pages have no computed answer: they look like those of the
other readers.

## The other categories

Version 2 also rates how much of the standard is drawn (33 small pages of one
color), what hostile files do (18, and 150 broken at random), how smooth
paging and zooming are, and how close pictures are to the computed answers.
By the formula of its site, with this reader as measured here:

| | Overall | Pages | Fidelity | Stability | Conformance | Interactivity |
|---|---:|---:|---:|---:|---:|---:|
| Corpeti | 97.5 | 100 | 93.2 | 100 | 100 | 94.1 |
| kret-pdf-engine | 89.3 | 100 | 94.1 | 94.4 | 75.8 | 82.2 |
| LaminaPDF | 88.8 | 100 | 79.9 | 83.3 | 97.0 | 83.8 |
| PDFinitivo | 88.4 | 100 | 81.0 | 100 | 90.9 | 70.3 |
| centollo | 88.3 | 100 | 76.0 | 94.4 | 100 | 71.0 |
| Galgo | 82.5 | 93.3 | 80.6 | 100 | 42.4 | 96.2 |

Interactivity: paging 1.2 ms, a jump 3.8, zooming to 4,000 pixels 7.8, all at
full marks; abismo in 756 ms gets 0.76 (full marks from 300 on). Not checked:
this reader under the sanitizers, as the arena does for those it can build.
`python3 bench/arena_v2.py conf|hostil|inter` runs them.

## Again

    git -C ~/projects/corpeti-bench/pdf-arena show REV:generar.py > generar.py
    python3 generar.py todos --semilla 836952754 --out DIR
    target/release/corpeti arena DIR/singularidad_X.pdf 1000 PREFIX PAGE

Answers come from `medir/referencia.py` there. Never fit anything to a seed or
to how these files are written: each round has others.
