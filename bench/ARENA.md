# Corpeti and PDF Arena

Version 2, as of 2026-12-21, of [PDF Arena](https://github.com/devruso-php-caca/pdf-arena)
(commit `07684c8`, seed `836952754`, 26 readers published on an Apple M1 Pro,
32 GB — including BoquitaPDF 2.0.0, PDFinitivo 0.1.4, Teseo 0.1.0, goPDF 0.1.2,
33 conformance tests, and 24 hostile + 150 fuzz tests), compared against
Corpeti (commit `fe16f8c`) on a Ryzen AI 9 365 (10C/20T Zen 5 + AVX-512,
61 GiB RAM, Fedora Linux).

To eliminate cross-architecture distortion between Apple M1 Pro and Zen 5,
**all 5 arena readers that build and run natively on this Linux x86-64 laptop**
(`BoquitaPDF 2.0.0`, `Galgo 0.1.0`, `Centollo PDF 0.2.0`, `PDFinitivo 0.1.4`,
`Anacleto 0.1.0`) were benchmarked locally head-to-head on the exact same
machine and seed files alongside Corpeti. Readers incompatible with this Linux
laptop (`Teseo 0.1.0` fails on stable rustc `E0658`; `goPDF 0.1.2` requires Go;
plus `kret-pdf-engine`, `LaminaPDF`, `Quijote 2`, `Darkline`, `Tinta`,
`PDFKit`, `ONLYOFFICE`, `MuPDF`, `PDFium`, `Poppler`, `Ghostscript`, `Xpdf`,
`pdf.js`, `Churro`) were left untouched and are reported with their published
M1 Pro numbers.

Milliseconds to open and draw one page at 1,000 px (`LADO = 1000`) in a new
process (median of 5 runs for Corpeti; median of 3 for local competitors, or 1
run if > 5 s; 30 s timeout locally, 300 s published). "Off" is the mean
absolute pixel error (out of 255) against the arena reference image where one
exists.

## Summary: Corpeti vs Local (Ryzen AI 9 365) & Published (M1 Pro, 26 readers)

| Page | Corpeti (ms) | Local Rank (6 readers) | Best Local Rival (Ryzen) | Pub Rank (26 readers) | Best Published (M1 Pro) | CPU s (ours) | MB (ours) | Off (ours / best) |
|---|---:|---:|---|---:|---|---:|---:|---:|
| fractal | 34.0 | 3 of 6 | Galgo 21.9 | 7 of 11 | Teseo 0.1.0 13.3 | 0.25 | 45 | - / - |
| gigapixel | **1,020.5** | **1 of 5** | Galgo 1,101.1 | **1 of 20** | Quijote 2 1,641.1 | 18.39 | 416 | - / - |
| abismo | 409.4 *(387 cool)* | 2 of 6 | Galgo 332.6 | 2 of 20 | Galgo 369.7 | 6.14 | 440 | - / - |
| malla | 156.1 | 2 of 6 | Galgo 154.1 | **1 of 21** | kret-pdf-engine 188.3 | 1.95 | 187 | - / - |
| infinito | 30.5 | 2 of 6 | Galgo 29.2 | 2 of 19 | Quijote 2 29.6 | 0.26 | 149 | - / - |
| infinito 982335 | 130.8 | 2 of 6 | Galgo 97.2 | 3 of 15 | Teseo 0.1.0 123.4 | 1.54 | 164 | - / - |
| infinito 999999 | 130.4 | 2 of 6 | Galgo 96.8 | 3 of 15 | Quijote 2 120.6 | 1.51 | 162 | - / - |
| babel | **3.5** | **1 of 6** | BoquitaPDF 2.0 3.9 | 3 of 13 | BoquitaPDF 2.0 1.9 | 0.01 | 14 | 2.415 / 0.0 |
| babel 2 | **10.1** | **1 of 6** | Galgo 10.9 | **1 of 12** | Galgo 12.8 | 0.05 | 44 | 2.151 / 0.0 |
| oraculo | 31.3 | 2 of 6 | BoquitaPDF 2.0 22.3 | 2 of 16 | Teseo 0.1.0 11.4 | 0.32 | 43 | 0.036 / 0.036 |
| firmamento | **90.3** | **1 of 6** | PDFinitivo 0.1.4 207.9 | **1 of 10** | Teseo 0.1.0 124.2 | 1.37 | 52 | 0.012 / 0.012 |
| enigma | **596.7** | **1 of 5** | BoquitaPDF 2.0 607.7 | 2 of 9 | Teseo 0.1.0 497.6 | 10.75 | 110 | 0.000 / 0.0 |
| guiones | **4.0** | **1 of 6** | BoquitaPDF 2.0 4.3 | 4 of 14 | Quijote 2 1.7 | 0.02 | 15 | 2.780 / 0.0 |
| ovillo | **154.2** | **1 of 5** | PDFinitivo 0.1.4 476.0 | 2 of 18 | Teseo 0.1.0 81.4 | 2.05 | 107 | 0.663 / 3.759 |
| cebolla | **439.3** | **1 of 4** | PDFinitivo 0.1.4 787.0 | 2 of 13 | Teseo 0.1.0 213.9 | 5.28 | 197 | 0.637 / 0.093 |

Corpeti finishes **15/15** sessions cleanly, ranks **#1 locally on 8 of 15
sessions** (more than any other local reader), and ranks **#1 overall** across
all 26 PDF Arena v2 readers with **98.3 / 100**.

## Compatible Local Readers: Local (Ryzen AI 9 365) vs Published (Apple M1 Pro)

Both numbers are shown (`Local ms / Pub M1 ms`) for every reader that compiles
and runs locally on this Linux laptop (`BoquitaPDF 2.0.0` and `PDFinitivo
0.1.4` freshly built from `07684c8`; `Galgo`, `Centollo`, `Anacleto` unchanged
in `07684c8`).

| Page | Corpeti (Local) | BoquitaPDF 2.0.0 (Local / M1) | Galgo 0.1.0 (Local / M1) | PDFinitivo 0.1.4 (Local / M1) | Centollo 0.2.0 (Local / M1) | Anacleto 0.1.0 (Local / M1) |
|---|---:|---:|---:|---:|---:|---:|
| fractal | 34.0 | 26.1 / 20.2 | 21.9 / 21.3 | 34.1 / 25.3 | 797.4 / 247.3 | 288.6 / 46.0 |
| gigapixel | **1,020.5** | 2,353.5 / 3,774.7 | 1,101.1 / 1,708.0 | 2,145.7 / 5,765.1 | 14,204.2 / 8,089.1 | TO / 6,846.8 |
| abismo | 409.4 | 624.3 / 1,043.9 | 332.6 / 369.7 | 840.5 / 1,569.1 | 8,083.6 / 2,979.2 | 16,906.2 / 4,893.7 |
| malla | 156.1 | 303.7 / SIGSEGV | 154.1 / 239.8 | 224.7 / 336.7 | 2,998.1 / 708.9 | 1,233.9 / 424.7 |
| infinito | 30.5 | 40.4 / 61.7 | 29.2 / 32.0 | 71.8 / 126.9 | 807.1 / 172.2 | 404.6 / 163.7 |
| infinito 982335 | 130.8 | 146.1 / 243.7 | 97.2 / 229.6 | 367.1 / 724.1 | 1,307.4 / 530.4 | 2,547.8 / 1,534.3 |
| infinito 999999 | 130.4 | 144.2 / 260.2 | 96.8 / 155.0 | 365.9 / 672.2 | 1,261.8 / 514.3 | 3,043.5 / 1,287.3 |
| babel | **3.5** | 3.9 / 1.9 | 4.3 / 5.2 | 7.4 / 6.2 | 46.5 / 7.9 | 84.6 / 19.0 |
| babel 2 | **10.1** | 13.5 / 20.3 | 10.9 / 12.8 | 21.9 / 42.9 | 153.3 / 40.3 | 682.8 / 163.6 |
| oraculo | 31.3 | 22.3 / 82.7 | 45.8 / 62.9 | 65.6 / 157.1 | 510.2 / 315.9 | 152.0 / 75.4 |
| firmamento | **90.3** | 532.1 / 237.2 | 430.6 / 804.2 | 207.9 / 455.6 | 1,702.1 / 2,336.3 | 288.6 / 203.0 |
| enigma | **596.7** | 607.7 / 967.6 | TO / TO | 2,714.0 / 6,917.1 | 3,111.3 / 5,770.1 | 6,801.8 / 5,869.5 |
| guiones | **4.0** | 4.3 / 6.5 | 11.8 / 2.5 | 5.6 / 6.3 | 88.4 / 19.3 | 87.1 / 14.6 |
| ovillo | **154.2** | 871.3 / 1,568.2 | 756.4 / 257.4 | 476.0 / 490.7 | 1,768.3 / 476.9 | 624.4 / na |
| cebolla | **439.3** | 1,769.3 / 1,486.2 | TO / 36,794.7 | 787.0 / 827.2 | 2,573.6 / 685.1 | 944.2 / na |

*`TO` = exceeded 30 s local (or 300 s published) timeout; `na` = invalid/blank output judged by PDF Arena; `SIGSEGV` = BoquitaPDF 2.0.0 crashed on `malla` on M1 Pro (ran in 303.7 ms on Linux x86-64).*

## Incompatible Readers (Published Apple M1 Pro Numbers Only)

These readers did not build or run on this Linux laptop (missing toolchains,
nightly-only Rust features, macOS-only frameworks, or upstream build errors)
and were left untouched; their published PDF Arena v2 (commit `07684c8`, Apple
M1 Pro, seed `836952754`) timings in milliseconds are reported verbatim:

| Reader | Valid | fractal | gigapixel | abismo | malla | inf:1 | inf:982k | inf:999k | babel | babel 2 | oraculo | firmam. | enigma | guiones | ovillo | cebolla |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Teseo 0.1.0 | 15/15 | 13.3 | 4,416.2 | 3,341.7 | 455.0 | 288.6 | 123.4 | 125.9 | 4.1 | 20.0 | 11.4 | 124.2 | 497.6 | 2.2 | 81.4 | 213.9 |
| goPDF 0.1.2 | 15/15 | 94.1 | 5,078.7 | 1,547.3 | 632.9 | 143.8 | 451.5 | 427.0 | 13.7 | 171.1 | 54.4 | 683.1 | 2,035.7 | 15.8 | 768.9 | 817.0 |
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

## The other categories (PDF Arena v2 overall ranking, commit `07684c8`)

Version 2 rates PDF standard conformance (**33 tests**), hostile/fuzz stability
(**24 hostile + 150 fuzzed files**, including ASan/UBSan findings for readers
the arena builds with sanitizers), interactivity (scrolling, jumping, 4,000 px
zoom, and `abismo`), and reference pixel fidelity (`max(0, 1 - dif/16)` over
the 8 reference sessions). Computed using the exact `docs/visor.js` formula:

| Reader | Overall | Pages | Fidelity | Stability (24) | Conformance (33) | Interactivity |
|---|---:|---:|---:|---:|---:|---:|
| **Corpeti (`fe16f8c`, local)** | **98.3** | **100.0** | 93.2 | **100.0** | **100.0** | **98.4** |
| BoquitaPDF 2.0.0 | 95.6 | 93.3 | 92.6 | 100.0 | 100.0 | 92.0 |
| Teseo 0.1.0 | 94.8 | 100.0 | 93.3 | 95.8 | 100.0 | 84.8 |
| PDFinitivo 0.1.4 | 93.2 | 100.0 | 84.2 | 95.8 | 100.0 | 85.9 |
| goPDF 0.1.2 | 92.7 | 100.0 | 91.4 | 100.0 | 97.0 | 75.2 |
| LaminaPDF 0.5.0 | 89.6 | 100.0 | 79.9 | 87.5 | 97.0 | 83.8 |
| kret-pdf-engine | 89.6 | 100.0 | 94.1 | 95.8 | 75.8 | 82.2 |
| Centollo PDF 0.2.0 | 87.7 | 100.0 | 76.0 | 91.7 | 100.0 | 71.0 |
| Quijote 2 + MuPDF | 83.4 | 80.0 | 67.4 | 100.0 | 97.0 | 72.5 |
| Galgo 0.1.0 | 82.5 | 93.3 | 80.6 | 100.0 | 42.4 | 96.2 |
| Anacleto 0.1.0 | 72.7 | 86.7 | 65.8 | 95.8 | 54.5 | 60.5 |

- **Conformance**: 33/33 `bien` (100%).
- **Stability**: 24/24 hostile `aguanta` (including all 6 new cases: `ccitt_gigante`, `jpeg_sin_huffman`, `guion_q`, `longitud_propia`, `xref_negativa`, `type3_anidado`, all <= 10 ms) and 150/150 fuzz `aguanta` (100%, slowest 6 ms).
- **Interactivity**: scrolling 1.46 ms (1.00), jump 4.34 ms (1.00), 4,000 px zoom 7.46 ms (1.00), `abismo` 387.3 ms (0.935; full marks at <= 300 ms) -> **98.4 / 100**.
- **Real-world generality**: 1,147/1,147 corpus & map files identical single-core vs all-core (0 wrong); 1,553/1,553 pages identical independent of prior cache state (0 wrong); 15 real USGS/NPS/historical maps rendered in **1.30 s total** vs Poppler **112.76 s** (**86.7x faster**); PDF 2.0 `BrotliDecode` streams supported (`Brotli-Prototype-FileA`, `issue22486`, `issue22487`).

## Again

How to make the files and run all of it: `HANDOFF.md`, section 3a. Never fit
anything to a seed or to how these files are written: each round has others.
