# Corpeti and PDF Arena

Version 2, as of 2026-12-21, of [PDF Arena](https://github.com/devruso-php-caca/pdf-arena)
(commit `e1f43df`, seed `836952754`, 24 readers published on an Apple M1 Pro,
32 GB), compared against Corpeti (commit `fe16f8c`) on a Ryzen AI 9 365
(10C/20T Zen 5 + AVX-512, 61 GiB RAM, Fedora Linux).

To eliminate cross-architecture distortion between Apple M1 Pro and Zen 5,
**all 5 arena readers that build and run natively on this Linux x86-64 laptop**
(`BoquitaPDF`, `Galgo`, `Centollo PDF`, `PDFinitivo`, `Anacleto`) were
benchmarked locally head-to-head on the exact same machine and seed files
alongside Corpeti. Readers incompatible with this Linux laptop (`kret-pdf-engine`,
`LaminaPDF`, `Quijote 2`, `Darkline`, `Tinta`, `PDFKit`, `ONLYOFFICE`, `MuPDF`,
`PDFium`, `Poppler`, `Ghostscript`, `Xpdf`, `pdf.js`, `Churro`, etc.) were left
untouched and are reported with their published M1 Pro numbers.

Milliseconds to open and draw one page at 1,000 px (`LADO = 1000`) in a new
process (median of 5 runs for Corpeti; median of 3 for local competitors, or 1
run if > 5 s; 30 s timeout locally, 300 s published). "Off" is the mean
absolute pixel error (out of 255) against the arena reference image where one
exists.

## Summary: Corpeti vs Local (Ryzen AI 9 365) & Published (M1 Pro, 24 readers)

| Page | Corpeti (ms) | Local Rank (6 readers) | Best Local Rival (Ryzen) | Pub Rank (24 readers) | Best Published (M1 Pro) | CPU s (ours) | MB (ours) | Off (ours / best) |
|---|---:|---:|---|---:|---|---:|---:|---:|
| fractal | 34.0 | 3 of 6 | BoquitaPDF 20.9 | 6 of 9 | kret-pdf-engine 18.8 | 0.25 | 45 | - / - |
| gigapixel | **1,020.5** | **1 of 5** | Galgo 1,101.1 | **1 of 18** | Quijote 2 1,641.1 | 18.39 | 416 | - / - |
| abismo | 409.4 | 2 of 6 | Galgo 332.6 | 2 of 18 | Galgo 369.7 | 6.14 | 440 | - / - |
| malla | 156.1 | 2 of 6 | Galgo 154.1 | **1 of 20** | kret-pdf-engine 188.3 | 1.95 | 187 | - / - |
| infinito | 30.5 | 2 of 6 | Galgo 29.2 | 2 of 17 | Quijote 2 29.6 | 0.26 | 149 | - / - |
| infinito 982335 | 130.8 | 2 of 6 | Galgo 97.2 | 2 of 13 | Quijote 2 125.8 | 1.54 | 164 | - / - |
| infinito 999999 | 130.4 | 2 of 6 | Galgo 96.8 | 2 of 13 | Quijote 2 120.6 | 1.51 | 162 | - / - |
| babel | **3.5** | **1 of 6** | Galgo 4.3 | 2 of 11 | Quijote 2 2.8 | 0.01 | 14 | 2.415 / 0.0 |
| babel 2 | 10.1 | 2 of 6 | BoquitaPDF 8.7 | **1 of 10** (tie) | BoquitaPDF 10.1 | 0.05 | 44 | 2.151 / 1.938 |
| oraculo | 31.3 | 2 of 6 | BoquitaPDF 25.8 | **1 of 14** | Quijote 2 50.4 | 0.32 | 43 | 0.036 / 0.016 |
| firmamento | **90.3** | **1 of 6** | Anacleto 288.6 | **1 of 8** | kret-pdf-engine 143.6 | 1.37 | 52 | 0.012 / 0.012 |
| enigma | **596.7** | **1 of 4** | BoquitaPDF 599.8 | **1 of 7** | BoquitaPDF 860.8 | 10.75 | 110 | 0.000 / 0.0 |
| guiones | **4.0** | **1 of 6** | BoquitaPDF 4.3 | 3 of 10 | Quijote 2 1.7 | 0.02 | 15 | 2.780 / 0.0 |
| ovillo | **154.2** | **1 of 5** | Galgo 756.4 | **1 of 14** | Galgo 257.4 | 2.05 | 107 | 0.663 / 14.775 |
| cebolla | **439.3** | **1 of 3** | BoquitaPDF 1,814.4 | **1 of 11** | Centollo PDF 685.1 | 5.28 | 197 | 0.637 / 0.069 |

Corpeti finishes **all 15 of 15** sessions cleanly (as do `BoquitaPDF`,
`Centollo PDF`, `kret-pdf-engine`, `LaminaPDF`, and `PDFinitivo` under the
300 s published limit; locally under 30 s, `Galgo`, `PDFinitivo`, and `Anacleto`
time out on 1–2 sessions). Compared against the previous Corpeti baseline
(`4ea30e8`), the largest wins are `gigapixel` (-130 ms, -11.3%), `enigma`
(-82 ms, -12.0%), `abismo` (-36 ms, -8.1%; 387 ms cool in interactivity),
`infinito 982335/999999` (-22 ms, -14.5%, RSS -55 MB), `babel 2` (-9.0 ms,
-47.2%, RSS -50.5%), `oraculo` (-7.7 ms, -19.7%), and `malla` (-5.8 ms).

## Compatible Local Readers: Local (Ryzen AI 9 365) vs Published (Apple M1 Pro)

Both numbers are shown (`Local ms / Pub M1 ms`) for every reader that runs
locally on this Linux laptop. Note that sequential benchmarking heats a thin
laptop over ~6 minutes, so later readers in a long batch (`Centollo`,
`PDFinitivo`, `Anacleto`) experience lower sustained turbo clocks on Linux than
on an M1 Pro; interleaved cool runs (e.g. `corpeti` vs `galgo` on `abismo` and
`malla`) track closely with the ratios below.

| Page | Corpeti (Local) | BoquitaPDF (Local / M1) | Galgo (Local / M1) | Centollo (Local / M1) | PDFinitivo (Local / M1) | Anacleto (Local / M1) |
|---|---:|---:|---:|---:|---:|---:|
| fractal | 34.0 | 20.9 / 20.3 | 21.9 / 21.3 | 797.4 / 247.3 | 132.3 / 28.4 | 288.6 / 46.0 |
| gigapixel | **1,020.5** | 1,970.3 / 3,587.5 | 1,101.1 / 1,708.0 | 14,204.2 / 8,089.1 | 6,702.5 / 5,409.7 | TO / 6,846.8 |
| abismo | 409.4 | 654.8 / 864.7 | 332.6 / 369.7 | 8,083.6 / 2,979.2 | 2,279.6 / 1,405.0 | 16,906.2 / 4,893.7 |
| malla | 156.1 | 272.9 / 562.7 | 154.1 / 239.8 | 2,998.1 / 708.9 | 611.3 / 365.2 | 1,233.9 / 424.7 |
| infinito | 30.5 | 43.7 / 55.2 | 29.2 / 32.0 | 807.1 / 172.2 | 254.6 / 130.2 | 404.6 / 163.7 |
| infinito 982335 | 130.8 | 154.8 / 244.4 | 97.2 / 229.6 | 1,307.4 / 530.4 | 1,166.1 / 520.2 | 2,547.8 / 1,534.3 |
| infinito 999999 | 130.4 | 145.6 / 235.0 | 96.8 / 155.0 | 1,261.8 / 514.3 | 1,107.5 / 541.2 | 3,043.5 / 1,287.3 |
| babel | **3.5** | 9.9 / 10.0 | 4.3 / 5.2 | 46.5 / 7.9 | 207.8 / 63.9 | 84.6 / 19.0 |
| babel 2 | 10.1 | 8.7 / 10.1 | 10.9 / 12.8 | 153.3 / 40.3 | 321.8 / 125.0 | 682.8 / 163.6 |
| oraculo | 31.3 | 25.8 / 76.8 | 45.8 / 62.9 | 510.2 / 315.9 | 173.5 / 167.3 | 152.0 / 75.4 |
| firmamento | **90.3** | 533.3 / 236.4 | 430.6 / 804.2 | 1,702.1 / 2,336.3 | 478.4 / 484.7 | 288.6 / 203.0 |
| enigma | **596.7** | 599.8 / 860.8 | TO / TO | 3,111.3 / 5,770.1 | TO / 79,163.6 | 6,801.8 / 5,869.5 |
| guiones | **4.0** | 4.3 / 4.6 | 11.8 / 2.5 | 88.4 / 19.3 | 109.4 / 10.2 | 87.1 / 14.6 |
| ovillo | **154.2** | 874.0 / 1,627.3 | 756.4 / 257.4 | 1,768.3 / 476.9 | 1,765.1 / 439.6 | 624.4 / na |
| cebolla | **439.3** | 1,814.4 / 1,642.8 | TO / 36,794.7 | 2,573.6 / 685.1 | TO / 22,043.7 | 944.2 / na |

*`TO` = exceeded 30 s local (or 300 s published) timeout; `na` = invalid/blank output judged by PDF Arena.*

## Incompatible Readers (Published Apple M1 Pro Numbers Only)

These readers did not build or run on this Linux laptop (macOS-only frameworks,
unavailable binaries, or upstream build incompatibilities) and were left
untouched; their published PDF Arena v2 (Apple M1 Pro, seed `836952754`)
timings in milliseconds are reported verbatim:

| Reader | Valid | fractal | gigapixel | abismo | malla | inf:1 | inf:982k | inf:999k | babel | babel 2 | oraculo | firmam. | enigma | guiones | ovillo | cebolla |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| kret-pdf-engine | 15/15 | 18.8 | 2,558.0 | 574.9 | 188.3 | 60.0 | 150.1 | 139.8 | 5.5 | 26.3 | 55.8 | 143.6 | 1,797.7 | 4.5 | 16,063.8 | 1,109.3 |
| LaminaPDF 0.5.0 | 15/15 | 1,530.2 | 5,266.4 | 3,892.4 | 667.9 | 2,118.9 | 1,847.6 | 1,871.9 | 8.7 | 82.5 | 855.4 | 1,816.0 | 46,949.8 | 6.7 | 1,177.9 | 2,694.5 |
| Quijote 2 + MuPDF | 12/15 | 20.8 | 1,641.1 | 560.2 | 399.5 | 29.6 | 125.8 | 120.6 | 2.8 | 26.9 | 50.4 | na | na | 1.7 | 345.2 | na |
| Churro 1 (PHP 8.6) | 11/15 | na | 13,665.0 | 17,402.7 | 4,103.2 | 5,709.0 | 12,220.6 | 11,488.3 | na | na | 346.5 | 6,955.6 | 32,764.6 | 129.1 | 8,927.4 | na |
| MuPDF 1.28.7 | 8/15 | TO | 29,370.5 | 13,076.8 | 10,473.3 | 40,459.2 | 211,377.8 | 207,183.7 | TO | TO | TO | TO | TO | TO | 29,329.3 | 128,454.9 |
| Darkline 68cc830 | 6/15 | fail | fail | fail | 10,301.1 | 5,842.2 | 7,505.8 | 6,576.7 | fail | fail | fail | fail | fail | fail | 4,120.3 | fail |
| PDFKit macOS | 5/15 | TO | 19,090.2 | 8,936.0 | 11,282.8 | 3,328.1 | TO | TO | TO | TO | TO | TO | TO | TO | TO | 64,980.7 |
| Ghostscript 10.08 | 5/15 | TO | 30,859.0 | TO | 98,021.0 | 10,740.0 | TO | TO | 17.0 | TO | TO | TO | TO | TO | TO | 64,634.0 |
| Tinta 0.2.0 | 4/15 | TO | 31,520.0 | 13,353.2 | 10,936.3 | TO | TO | TO | TO | TO | 34,776.3 | TO | TO | TO | TO | TO |
| PDFium 8206 | 2/15 | TO | TO | TO | 5,148.5 | 3,368.4 | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO |
| Poppler 24.04 | 2/15 | TO | TO | 23,930.8 | TO | 23,365.4 | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO |
| pdf.js 6.5.438 | 2/15 | TO | TO | 102,153.2 | 35,524.6 | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO |
| ONLYOFFICE 10.0 | 1/15 | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO | 29,388.5 |
| Xpdf 4.06 | 1/15 | TO | 53,308.0 | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO | TO |

## The other categories (PDF Arena v2 overall ranking)

Version 2 also rates PDF standard conformance (33 tests), hostile/fuzz
stability (18 hostile + 150 fuzzed files), interactivity (scrolling, jumping,
4,000 px zoom, and `abismo`), and reference pixel fidelity. By the formula of
the arena site, with Corpeti measured locally (`python3 bench/arena_v2.py
conf|hostil|inter`):

| Reader | Overall | Pages | Fidelity | Stability | Conformance | Interactivity |
|---|---:|---:|---:|---:|---:|---:|
| **Corpeti (`fe16f8c`)** | **98.3** | **100** | 93.2 | **100** | **100** | **98.4** |
| kret-pdf-engine | 89.3 | 100 | 94.1 | 94.4 | 75.8 | 82.2 |
| LaminaPDF | 88.8 | 100 | 79.9 | 83.3 | 97.0 | 83.8 |
| PDFinitivo | 88.4 | 100 | 81.0 | 100 | 90.9 | 70.3 |
| Centollo PDF | 88.3 | 100 | 76.0 | 94.4 | 100 | 71.0 |
| Galgo | 82.5 | 93.3 | 80.6 | 100 | 42.4 | 96.2 |

- **Conformance**: 33/33 `bien` (100%).
- **Stability**: 18/18 hostile `aguanta` and 150/150 fuzz `aguanta` (100%, slowest fuzz file 6 ms).
- **Interactivity**: scrolling 1.46 ms (1.00), jump 4.34 ms (1.00), 4,000 px zoom 7.46 ms (1.00), `abismo` 387.3 ms (0.935; full marks at <= 300 ms) -> **98.4 / 100**.
- **Real-world generality**: 1,147/1,147 corpus & map files identical single-core vs all-core (0 wrong); 1,553/1,553 pages identical independent of prior cache state (0 wrong); 15 real USGS/NPS/historical maps rendered in **1.30 s total** vs Poppler **112.76 s** (**86.7x faster**); PDF 2.0 `BrotliDecode` streams supported (`Brotli-Prototype-FileA`, `issue22486`, `issue22487`).

## Again

How to make the files and run all of it: `HANDOFF.md`, section 3a. Never fit
anything to a seed or to how these files are written: each round has others.
