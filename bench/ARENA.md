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
| fractal  | 28.2 | 5 of 9 | kret-pdf-engine 18.8 | 1.50 | 0.22 / 0.06 | 45 / 24 | - / - |
| gigapixel  | 1,153.7 | 1 of 18 | Quijote 2 1,641.1 | 0.70 | 19.82 / 10.55 | 372 / 103 | - / - |
| abismo  | 447.2 | 2 of 18 | Galgo 369.7 | 1.21 | 6.15 / 2.28 | 382 / 365 | - / - |
| malla  | 161.5 | 1 of 20 | kret-pdf-engine 188.3 | 0.86 | 2.04 / 0.99 | 186 / 108 | - / - |
| infinito  | 32.2 | 3 of 17 | Quijote 2 29.6 | 1.09 | 0.24 / 0.13 | 146 / 85 | - / - |
| infinito 982335  | 158.8 | 3 of 13 | Quijote 2 125.8 | 1.26 | 1.71 / 0.69 | 213 / 149 | - / - |
| infinito 999999  | 159.5 | 4 of 13 | Quijote 2 120.6 | 1.32 | 1.71 / 0.69 | 216 / 148 | - / - |
| babel  | 4.2 | 2 of 11 | Quijote 2 2.8 | 1.50 | 0.01 / 0.01 | 15 / 15 | 2.415 / 0.0 |
| babel 2  | 19.6 | 3 of 10 | BoquitaPDF 9.9 | 1.98 | 0.16 / 0.06 | 89 / 11 | 2.151 / 1.938 |
| oraculo  | 38.2 | 1 of 14 | Quijote 2 50.4 | 0.76 | 0.38 / 0.29 | 50 / 29 | 0.036 / 0.016 |
| firmamento  | 89.6 | 1 of 8 | kret-pdf-engine 143.6 | 0.62 | 1.27 / 0.85 | 55 / 26 | 0.012 / 0.012 |
| enigma  | 676.7 | 1 of 7 | BoquitaPDF 796.1 | 0.85 | 11.73 / 5.58 | 127 / 53 | 0.000 / 0.0 |
| guiones  | 4.1 | 3 of 12 | Quijote 2 1.7 | 2.41 | 0.02 / 0.01 | 15 / 11 | 2.780 / 0.0 |
| ovillo  | 160.7 | 1 of 16 | Galgo 257.4 | 0.62 | 1.98 / 1.77 | 112 / 130 | 0.663 / 14.775 |
| cebolla  | 434.6 | 1 of 11 | centollo-pdf 685.1 | 0.63 | 5.14 / 2.40 | 188 / 100 | 0.637 / 0.069 |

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
| Corpeti | 98.2 | 100 | 93.2 | 100 | 100 | 97.9 |
| kret-pdf-engine | 89.3 | 100 | 94.1 | 94.4 | 75.8 | 82.2 |
| LaminaPDF | 88.8 | 100 | 79.9 | 83.3 | 97.0 | 83.8 |
| PDFinitivo | 88.4 | 100 | 81.0 | 100 | 90.9 | 70.3 |
| centollo | 88.3 | 100 | 76.0 | 94.4 | 100 | 71.0 |
| Galgo | 82.5 | 93.3 | 80.6 | 100 | 42.4 | 96.2 |

Interactivity: paging 1.4 ms, a jump 3.5, zooming to 4,000 pixels 7.3, all at
full marks; abismo in 417 ms gets 0.92 (full marks from 300 on). Not checked:
this reader under the sanitizers, as the arena does for those it can build.
`python3 bench/arena_v2.py conf|hostil|inter` runs them.

## Again

How to make the files and run all of it: `HANDOFF.md`, section 3a. Never fit
anything to a seed or to how these files are written: each round has others.
