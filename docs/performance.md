# Performance and resource tradeoffs

The [README](../README.md#performance) shows the measured competing-crate
comparison near the top. [DESIGN.md](../DESIGN.md) describes algorithms,
dispatch and memory ownership; [CORRECTNESS.md](../CORRECTNESS.md) describes
validation and its limits.

## Public conversion results

Measured **2026-12-02**, source
[`1936f6b13b8bd2d7d25aca5a32f1e02ce4d374d5`](https://github.com/elichai/faster-base58/commit/1936f6b13b8bd2d7d25aca5a32f1e02ce4d374d5).
Ordinary public consumers call `Base58::bitcoin().encode(..).onto(..)` and
`Base58::bitcoin().decode(..).onto(..)` from `code_size.py` cdylibs/modules.
Release opt-level 3, 16 codegen units, generic CPU flags (`RUSTFLAGS=""`),
fat LTO and LTO off for native, fat LTO for scalar Wasm. Default and `cache`
are separate builds. No-allocation disables default features. No `__internals`,
`check`, `compact`, allocation counting or `target-cpu=native` is enabled.
Comparators use bs58 0.5.1 and five8 1.0.0 with default features.

Effective LTO is selected with `CARGO_PROFILE_RELEASE_LTO=fat` or `off`. The
generated probe manifest says fat; its text does not capture that environment
override.

| Platform | Compiler / runtime | Clock / sampling |
| --- | --- | --- |
| Apple M5 Pro, macOS 26.7.3, AArch64, AC power | Rust 1.99.1 / LLVM 23.1.1 | Process CPU; 5 processes × 3 file copies |
| GCP AMD EPYC 9B45, Linux, generic x86-64, CPU 1 pinned | Rust 1.99.0 / LLVM 23.1.1 | Process CPU; 3 processes × 4 file copies |
| Scalar Wasm on M5 | Rust 1.99.1; Node 26.14.0 / V8 14.6.202.34 | V8 elapsed; 5 processes |

All libraries are interleaved within each process in three timed batches,
calibrated to at least 10 ms. Each retained process/copy cell is its median batch
time. Absolute medians first take each copy's median over processes, then the
median over copies. Ranges span all retained process/copy cells. Individual batch
values are not retained. All observations from each completed cohort are retained;
none are adjusted by control ratios.
Loader and timed order rotate partially; their effects are not independently balanced.

Fixtures are deterministic random bytes with a nonzero first byte. Caller buffers
are outside timing. Native buffers are 64-byte aligned and reused; native untimed
checks poison the expected output before each label. Wasm allocates and copies
caller buffers outside each timed batch and reuses them within the repeated-call
interval. Both workers check each library's output outside timing. Internal codec
workspace allocation is timed. Decode uses prevalidated UTF-8 while Base58 digit
validation remains inside the decoder. Cache timings exclude first-use table setup.

All compared artifacts are built before timing each cohort. GCP uses the shared
VM lock and CPU 1, and disables transparent huge pages for the warm cohort.
An unmeasured 10-second busy loop primes CPU 1 before the GCP warm run.
The runner applies no realtime-scheduler or ASLR overrides. M5 power and
thermal receipts bracket the complete run; background desktop activity is not
isolated. Wasm uses `--no-liftoff --no-wasm-lazy-compilation
--no-wasm-async-compilation`. Native CPU clocks and V8 elapsed time are separate
measurement scopes.

![Public conversion times on Apple M5 Pro](../assets/graphs/m5-public.svg)

![Public conversion times on AMD EPYC 9B45 (GCP, generic x86-64)](../assets/graphs/gcp-public.svg)

![Public conversion times on Scalar WebAssembly on Apple M5 Pro (Node/V8)](../assets/graphs/wasm-public.svg)

### Complete warm timings

Each conversion cell labels **Encode** and **Decode**. A range is shown when the
observed process/copy maximum exceeds the minimum by more than 3%; it is not a confidence interval.
Figures plot linear conversion latency across 0 – 128 KiB with the vertical axis framed to Auto,
Auto + cache and No allocation; bs58 exits the top edge, and five8 (32/64 B) and 144 KiB – 4 MiB
appear in the tables.

In fat-LTO tables, Auto cells show **peak internal heap** beside each direction's
timing. These are separate, untimed public-consumer measurements at
the same decoded byte counts, with input and output storage excluded. Warm peaks
include cached tables retained by the first call. The [heap protocol](#cache-and-memory)
defines their fixtures and cache state. LTO-off tables contain timings only.

<details>
<summary>Apple M5 Pro / fat LTO</summary>

| Payload | Auto | Auto + cache | No allocation | bs58 | five8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0 B | Encode: 1.39 ns [1.34 ns, 1.42 ns]; heap 0 B<br>Decode: 1.41 ns [1.36 ns, 1.47 ns]; heap 0 B | Encode: 1.38 ns [1.34 ns, 1.44 ns]; heap 0 B<br>Decode: 1.39 ns [1.37 ns, 1.46 ns]; heap 0 B | Encode: 1.42 ns [1.38 ns, 1.45 ns]<br>Decode: 1.54 ns [1.5 ns, 1.57 ns] | Encode: 1 ns [0.906 ns, 1.02 ns]<br>Decode: 0.699 ns [0.672 ns, 0.788 ns] | Encode: —<br>Decode: — |
| 1 B | Encode: 1.71 ns [1.63 ns, 1.79 ns]; heap 0 B<br>Decode: 1.69 ns; heap 0 B | Encode: 1.74 ns [1.6 ns, 1.76 ns]; heap 0 B<br>Decode: 1.69 ns; heap 0 B | Encode: 1.77 ns [1.72 ns, 1.79 ns]<br>Decode: 1.91 ns [1.86 ns, 1.93 ns] | Encode: 2.06 ns [1.93 ns, 2.23 ns]<br>Decode: 1.89 ns [1.65 ns, 2.04 ns] | Encode: —<br>Decode: — |
| 8 B | Encode: 9.52 ns [9.4 ns, 9.79 ns]; heap 0 B<br>Decode: 6.18 ns [5.99 ns, 6.27 ns]; heap 0 B | Encode: 9.57 ns [9.45 ns, 9.73 ns]; heap 0 B<br>Decode: 6.28 ns [6.06 ns, 6.39 ns]; heap 0 B | Encode: 8.91 ns [8.72 ns, 9.08 ns]<br>Decode: 6.46 ns [6.24 ns, 6.74 ns] | Encode: 58.5 ns [55.2 ns, 68.6 ns]<br>Decode: 24.2 ns [23.2 ns, 25.4 ns] | Encode: —<br>Decode: — |
| 16 B | Encode: 13.6 ns [13.2 ns, 13.9 ns]; heap 0 B<br>Decode: 7.62 ns [7.45 ns, 7.85 ns]; heap 0 B | Encode: 13.5 ns [13.3 ns, 14 ns]; heap 0 B<br>Decode: 7.64 ns [7.5 ns, 7.87 ns]; heap 0 B | Encode: 13.2 ns [12.8 ns, 13.5 ns]<br>Decode: 7.86 ns [7.75 ns, 8 ns] | Encode: 199 ns [197 ns, 206 ns]<br>Decode: 85 ns [82.6 ns, 88.7 ns] | Encode: —<br>Decode: — |
| 21 B | Encode: 15.1 ns [14.6 ns, 15.7 ns]; heap 0 B<br>Decode: 9.83 ns [9.57 ns, 9.95 ns]; heap 0 B | Encode: 14.8 ns [14.4 ns, 15.8 ns]; heap 0 B<br>Decode: 10.2 ns; heap 0 B | Encode: 14.7 ns [14.3 ns, 15.2 ns]<br>Decode: 10.1 ns [9.92 ns, 10.4 ns] | Encode: 344 ns [334 ns, 367 ns]<br>Decode: 128 ns [125 ns, 133 ns] | Encode: —<br>Decode: — |
| 22 B | Encode: 15.9 ns [15.6 ns, 16.3 ns]; heap 0 B<br>Decode: 10.6 ns [10.4 ns, 10.8 ns]; heap 0 B | Encode: 15.9 ns [15.7 ns, 16.6 ns]; heap 0 B<br>Decode: 10.6 ns [10.3 ns, 10.8 ns]; heap 0 B | Encode: 16.1 ns [15.7 ns, 16.9 ns]<br>Decode: 10.6 ns [10.3 ns, 10.8 ns] | Encode: 409 ns [406 ns, 426 ns]<br>Decode: 150 ns [146 ns, 155 ns] | Encode: —<br>Decode: — |
| 23 B | Encode: 18.6 ns [18.3 ns, 20.1 ns]; heap 0 B<br>Decode: 11.2 ns [11.1 ns, 11.5 ns]; heap 0 B | Encode: 18.7 ns [18.4 ns, 19.4 ns]; heap 0 B<br>Decode: 11.1 ns [11.1 ns, 11.5 ns]; heap 0 B | Encode: 18.7 ns [18.3 ns, 19.6 ns]<br>Decode: 11.1 ns [11.1 ns, 11.5 ns] | Encode: 429 ns [423 ns, 463 ns]<br>Decode: 165 ns [161 ns, 174 ns] | Encode: —<br>Decode: — |
| 31 B | Encode: 23.2 ns [22.8 ns, 24.2 ns]; heap 0 B<br>Decode: 16.9 ns [16.3 ns, 17.5 ns]; heap 0 B | Encode: 23.4 ns [22.8 ns, 24.4 ns]; heap 0 B<br>Decode: 16.9 ns [16.6 ns, 17.4 ns]; heap 0 B | Encode: 23.8 ns [23.1 ns, 24.9 ns]<br>Decode: 16.7 ns [16.4 ns, 17.4 ns] | Encode: 746 ns [730 ns, 790 ns]<br>Decode: 316 ns [311 ns, 325 ns] | Encode: —<br>Decode: — |
| 32 B | Encode: 11.9 ns [11.8 ns, 12.2 ns]; heap 0 B<br>Decode: 13.5 ns [13.4 ns, 13.8 ns]; heap 0 B | Encode: 11.8 ns [11.6 ns, 12.1 ns]; heap 0 B<br>Decode: 13.4 ns [13.3 ns, 13.8 ns]; heap 0 B | Encode: 11.8 ns<br>Decode: 13.5 ns [13.3 ns, 13.8 ns] | Encode: 797 ns [778 ns, 835 ns]<br>Decode: 328 ns [320 ns, 346 ns] | Encode: 31.4 ns [30.4 ns, 33.6 ns]<br>Decode: 32.2 ns [31.7 ns, 33 ns] |
| 33 B | Encode: 23.4 ns [22.8 ns, 24.3 ns]; heap 0 B<br>Decode: 14 ns [13.8 ns, 14.4 ns]; heap 0 B | Encode: 23.1 ns [22.6 ns, 24.2 ns]; heap 0 B<br>Decode: 14 ns [13.7 ns, 14.3 ns]; heap 0 B | Encode: 23.4 ns [23 ns, 24.5 ns]<br>Decode: 13.8 ns | Encode: 811 ns [803 ns, 849 ns]<br>Decode: 351 ns [346 ns, 359 ns] | Encode: —<br>Decode: — |
| 52 B | Encode: 44.3 ns [43.4 ns, 45.9 ns]; heap 0 B<br>Decode: 22.8 ns [22.6 ns, 29.4 ns]; heap 0 B | Encode: 46.3 ns [45.5 ns, 48 ns]; heap 47 KiB<br>Decode: 23.1 ns [22.9 ns, 30.4 ns]; heap 0 B | Encode: 46.3 ns [45.2 ns, 47.6 ns]<br>Decode: 22.7 ns [22.4 ns, 25.3 ns] | Encode: 1.91 µs [1.9 µs, 1.99 µs]<br>Decode: 862 ns [830 ns, 1.01 µs] | Encode: —<br>Decode: — |
| 63 B | Encode: 58 ns [55.7 ns, 60.8 ns]; heap 0 B<br>Decode: 29.4 ns [29.2 ns, 30.3 ns]; heap 0 B | Encode: 53.7 ns [53 ns, 56.6 ns]; heap 47 KiB<br>Decode: 29.6 ns [29.2 ns, 30.6 ns]; heap 0 B | Encode: 59.1 ns [57.3 ns, 62.4 ns]<br>Decode: 29.4 ns [29.1 ns, 30.5 ns] | Encode: 2.89 µs [2.84 µs, 3.08 µs]<br>Decode: 1.16 µs [1.13 µs, 1.23 µs] | Encode: —<br>Decode: — |
| 64 B | Encode: 23.6 ns [23.3 ns, 24.4 ns]; heap 0 B<br>Decode: 25.6 ns [25.2 ns, 26.8 ns]; heap 0 B | Encode: 23.8 ns [23.5 ns, 24.9 ns]; heap 0 B<br>Decode: 25.9 ns [25.7 ns, 28.3 ns]; heap 0 B | Encode: 24.1 ns [23.6 ns, 24.8 ns]<br>Decode: 25.3 ns [25.1 ns, 26.6 ns] | Encode: 2.93 µs [2.9 µs, 3.13 µs]<br>Decode: 1.16 µs [1.13 µs, 1.25 µs] | Encode: 75.3 ns [71.1 ns, 82.2 ns]<br>Decode: 95.1 ns [92.7 ns, 101 ns] |
| 65 B | Encode: 57 ns [55.4 ns, 60 ns]; heap 0 B<br>Decode: 26.2 ns [25.9 ns, 26.8 ns]; heap 0 B | Encode: 69.9 ns [68.2 ns, 72.1 ns]; heap 47 KiB<br>Decode: 26.6 ns; heap 0 B | Encode: 60.1 ns [59.2 ns, 62.3 ns]<br>Decode: 26.2 ns | Encode: 3.11 µs [3.06 µs, 3.21 µs]<br>Decode: 1.2 µs [1.16 µs, 1.22 µs] | Encode: —<br>Decode: — |
| 128 B | Encode: 115 ns [112 ns, 139 ns]; heap 0 B<br>Decode: 63.5 ns [62.4 ns, 65 ns]; heap 0 B | Encode: 111 ns [108 ns, 123 ns]; heap 47 KiB<br>Decode: 63.8 ns [63.2 ns, 65.4 ns]; heap 0 B | Encode: 150 ns [148 ns, 167 ns]<br>Decode: 62.5 ns [62.1 ns, 65.1 ns] | Encode: 13.4 µs [13.2 µs, 15.7 µs]<br>Decode: 4.69 µs [4.6 µs, 4.85 µs] | Encode: —<br>Decode: — |
| 256 B | Encode: 432 ns [423 ns, 442 ns]; heap 0 B<br>Decode: 159 ns [157 ns, 164 ns]; heap 0 B | Encode: 233 ns [229 ns, 245 ns]; heap 47 KiB<br>Decode: 160 ns; heap 0 B | Encode: 505 ns [496 ns, 519 ns]<br>Decode: 158 ns [157 ns, 162 ns] | Encode: 57.3 µs [56.4 µs, 59.2 µs]<br>Decode: 19 µs [18.7 µs, 20 µs] | Encode: —<br>Decode: — |
| 512 B | Encode: 1.55 µs [1.52 µs, 1.62 µs]; heap 0 B<br>Decode: 514 ns [507 ns, 524 ns]; heap 0 B | Encode: 586 ns [571 ns, 604 ns]; heap 47 KiB<br>Decode: 504 ns; heap 40.2 KiB | Encode: 1.91 µs [1.87 µs, 1.95 µs]<br>Decode: 515 ns [506 ns, 524 ns] | Encode: 233 µs [231 µs, 240 µs]<br>Decode: 77.2 µs [76.5 µs, 79.8 µs] | Encode: —<br>Decode: — |
| 1 KiB | Encode: 3.31 µs [3.21 µs, 3.45 µs]; heap 0 B<br>Decode: 1.76 µs [1.73 µs, 1.82 µs]; heap 0 B | Encode: 1.95 µs; heap 182 KiB<br>Decode: 1.66 µs [1.63 µs, 1.71 µs]; heap 154 KiB | Encode: 7.32 µs [7.22 µs, 8.4 µs]<br>Decode: 1.79 µs [1.75 µs, 1.82 µs] | Encode: 954 µs [937 µs, 1.09 ms]<br>Decode: 315 µs [310 µs, 332 µs] | Encode: —<br>Decode: — |
| 1,504 B | Encode: 6.47 µs [6.33 µs, 6.89 µs]; heap 0 B<br>Decode: 3.58 µs [3.51 µs, 3.63 µs]; heap 0 B | Encode: 4 µs [3.91 µs, 4.05 µs]; heap 712 KiB<br>Decode: 3.45 µs; heap 602 KiB | Encode: 15.5 µs [15.1 µs, 15.9 µs]<br>Decode: 3.64 µs [3.61 µs, 3.72 µs] | Encode: 2.07 ms [2.03 ms, 2.24 ms]<br>Decode: 687 µs [671 µs, 713 µs] | Encode: —<br>Decode: — |
| 1,875 B | Encode: 9.79 µs [9.68 µs, 10.1 µs]; heap 0 B<br>Decode: 5.41 µs [5.29 µs, 5.65 µs]; heap 0 B | Encode: 5.91 µs; heap 712 KiB<br>Decode: 5.13 µs [5.06 µs, 5.25 µs]; heap 602 KiB | Encode: 23.5 µs [23.2 µs, 24.2 µs]<br>Decode: 5.53 µs [5.48 µs, 5.74 µs] | Encode: 3.21 ms [3.15 ms, 3.35 ms]<br>Decode: 1.1 ms [1.05 ms, 1.16 ms] | Encode: —<br>Decode: — |
| 2 KiB | Encode: 11 µs; heap 0 B<br>Decode: 6.53 µs [6.42 µs, 7.03 µs]; heap 0 B | Encode: 6.84 µs [6.77 µs, 7.04 µs]; heap 712 KiB<br>Decode: 5.99 µs [5.92 µs, 7.82 µs]; heap 602 KiB | Encode: 28.2 µs [27.6 µs, 29.4 µs]<br>Decode: 6.64 µs [6.6 µs, 7.93 µs] | Encode: 3.82 ms<br>Decode: 1.28 ms [1.25 ms, 1.42 ms] | Encode: —<br>Decode: — |
| 4 KiB | Encode: 39.6 µs [38.5 µs, 40 µs]; heap 0 B<br>Decode: 25.4 µs [24.8 µs, 27.1 µs]; heap 0 B | Encode: 28.8 µs [28.6 µs, 30.1 µs]; heap 2.76 MiB<br>Decode: 24.9 µs [24.6 µs, 26.2 µs]; heap 2.32 MiB | Encode: 105 µs<br>Decode: 25.7 µs [25.4 µs, 27.2 µs] | Encode: 15.2 ms<br>Decode: 5.05 ms [5 ms, 5.6 ms] | Encode: —<br>Decode: — |
| 8 KiB | Encode: 135 µs [133 µs, 138 µs]; heap 86.9 KiB<br>Decode: 70.2 µs [68.9 µs, 72.2 µs]; heap 67.3 KiB | Encode: 121 µs [118 µs, 127 µs]; heap 11 MiB<br>Decode: 68.9 µs; heap 222 KiB | Encode: 407 µs [403 µs, 422 µs]<br>Decode: 99 µs [96.8 µs, 99.8 µs] | Encode: 61 ms [60.6 ms, 64.5 ms]<br>Decode: 20.4 ms [20.1 ms, 21.6 ms] | Encode: —<br>Decode: — |
| 16 KiB | Encode: 302 µs; heap 173 KiB<br>Decode: 171 µs [168 µs, 175 µs]; heap 134 KiB | Encode: 300 µs; heap 173 KiB<br>Decode: 169 µs [167 µs, 172 µs]; heap 288 KiB | Encode: 1.63 ms [1.6 ms, 1.68 ms]<br>Decode: 387 µs [381 µs, 399 µs] | Encode: 246 ms [243 ms, 261 ms]<br>Decode: 81.7 ms [81.2 ms, 83.8 ms] | Encode: —<br>Decode: — |
| 24 KiB | Encode: 456 µs; heap 235 KiB<br>Decode: 289 µs; heap 228 KiB | Encode: 454 µs; heap 235 KiB<br>Decode: 285 µs; heap 831 KiB | Encode: 3.64 ms [3.56 ms, 3.69 ms]<br>Decode: 867 µs [850 µs, 883 µs] | Encode: 551 ms [549 ms, 572 ms]<br>Decode: 184 ms [183 ms, 190 ms] | Encode: —<br>Decode: — |
| 28 KiB | Encode: 492 µs [489 µs, 506 µs]; heap 269 KiB<br>Decode: 347 µs [340 µs, 370 µs]; heap 256 KiB | Encode: 493 µs; heap 269 KiB<br>Decode: 344 µs [338 µs, 358 µs]; heap 858 KiB | Encode: 4.89 ms [4.86 ms, 5.01 ms]<br>Decode: 1.16 ms [1.15 ms, 1.19 ms] | Encode: 749 ms [742 ms, 775 ms]<br>Decode: 250 ms [249 ms, 268 ms] | Encode: —<br>Decode: — |
| 32 KiB | Encode: 670 µs; heap 346 KiB<br>Decode: 402 µs [400 µs, 415 µs]; heap 272 KiB | Encode: 666 µs; heap 346 KiB<br>Decode: 399 µs; heap 426 KiB | Encode: 6.38 ms [6.31 ms, 6.54 ms]<br>Decode: 1.53 ms [1.5 ms, 1.57 ms] | Encode: 979 ms [970 ms, 999 ms]<br>Decode: 325 ms [321 ms, 339 ms] | Encode: —<br>Decode: — |
| 36 KiB | Encode: 761 µs [748 µs, 786 µs]; heap 371 KiB<br>Decode: 495 µs [488 µs, 513 µs]; heap 428 KiB | Encode: 760 µs [750 µs, 779 µs]; heap 371 KiB<br>Decode: 492 µs [486 µs, 511 µs]; heap 1.16 MiB | Encode: 7.99 ms [7.92 ms, 8.42 ms]<br>Decode: 1.91 ms [1.89 ms, 1.96 ms] | Encode: 1.24 s [1.23 s, 1.3 s]<br>Decode: 412 ms [407 ms, 439 ms] | Encode: —<br>Decode: — |
| 48 KiB | Encode: 1.02 ms [1.01 ms, 1.07 ms]; heap 472 KiB<br>Decode: 677 µs [642 µs, 692 µs]; heap 467 KiB | Encode: 1.03 ms [1.01 ms, 1.1 ms]; heap 472 KiB<br>Decode: 668 µs [632 µs, 683 µs]; heap 1.04 MiB | Encode: 14.6 ms [14.3 ms, 15.5 ms]<br>Decode: 3.38 ms [3.23 ms, 3.5 ms] | Encode: 2.2 s [2.18 s, 2.38 s]<br>Decode: 733 ms [726 ms, 778 ms] | Encode: —<br>Decode: — |
| 64 KiB | Encode: 1.49 ms [1.43 ms, 1.54 ms]; heap 691 KiB<br>Decode: 931 µs [902 µs, 949 µs]; heap 548 KiB | Encode: 1.49 ms [1.42 ms, 1.51 ms]; heap 691 KiB<br>Decode: 927 µs [900 µs, 935 µs]; heap 703 KiB | Encode: 25.4 ms [25.1 ms, 26.9 ms]<br>Decode: 6.03 ms [5.79 ms, 6.16 ms] | Encode: 3.91 s [3.91 s, 4.12 s]<br>Decode: 1.3 s | Encode: —<br>Decode: — |
| 128 KiB | Encode: 3.32 ms [3.21 ms, 3.4 ms]; heap 1.16 MiB<br>Decode: 2.16 ms [2.09 ms, 2.21 ms]; heap 1.08 MiB | Encode: 3.31 ms [3.23 ms, 3.39 ms]; heap 1.16 MiB<br>Decode: 2.13 ms [2.08 ms, 2.18 ms]; heap 1.23 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 144 KiB | Encode: 3.75 ms [3.63 ms, 3.82 ms]; heap 1.26 MiB<br>Decode: 2.61 ms [2.52 ms, 2.64 ms]; heap 1.52 MiB | Encode: 3.73 ms [3.62 ms, 3.78 ms]; heap 1.26 MiB<br>Decode: 2.61 ms [2.52 ms, 2.63 ms]; heap 2.11 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 256 KiB | Encode: 7.33 ms [7.15 ms, 7.44 ms]; heap 2.13 MiB<br>Decode: 4.94 ms [4.8 ms, 5.02 ms]; heap 1.97 MiB | Encode: 7.33 ms [7.12 ms, 7.43 ms]; heap 2.13 MiB<br>Decode: 4.89 ms [4.78 ms, 4.96 ms]; heap 2.56 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 512 KiB | Encode: 16.2 ms; heap 4.08 MiB<br>Decode: 11.1 ms [10.8 ms, 11.4 ms]; heap 3.76 MiB | Encode: 16.2 ms [15.8 ms, 16.4 ms]; heap 4.08 MiB<br>Decode: 11.1 ms [10.8 ms, 11.3 ms]; heap 4.35 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 1 MiB | Encode: 35.4 ms; heap 7.97 MiB<br>Decode: 24.9 ms; heap 7.33 MiB | Encode: 35.4 ms [34.8 ms, 36.2 ms]; heap 7.97 MiB<br>Decode: 24.8 ms; heap 7.48 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 2 MiB | Encode: 77.6 ms [76.3 ms, 79 ms]; heap 15.7 MiB<br>Decode: 55.5 ms [54.5 ms, 56.8 ms]; heap 14.5 MiB | Encode: 77.7 ms [76.2 ms, 79.2 ms]; heap 15.7 MiB<br>Decode: 55.4 ms; heap 15.1 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 4 MiB | Encode: 169 ms; heap 31.3 MiB<br>Decode: 123 ms; heap 28.8 MiB | Encode: 169 ms [166 ms, 172 ms]; heap 31.3 MiB<br>Decode: 123 ms; heap 29.4 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |

</details>

<details>
<summary>Apple M5 Pro / off LTO</summary>

| Payload | Auto | Auto + cache | No allocation | bs58 | five8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0 B | Encode: 1.23 ns [1.16 ns, 1.45 ns]<br>Decode: 0.931 ns [0.844 ns, 0.949 ns] | Encode: 1.53 ns [1.16 ns, 1.66 ns]<br>Decode: 0.929 ns [0.837 ns, 0.949 ns] | Encode: 1.22 ns [0.976 ns, 1.42 ns]<br>Decode: 0.905 ns [0.831 ns, 0.962 ns] | Encode: 1.29 ns [1.18 ns, 1.4 ns]<br>Decode: 1.85 ns [1.83 ns, 1.91 ns] | Encode: —<br>Decode: — |
| 1 B | Encode: 1.36 ns [1.23 ns, 1.4 ns]<br>Decode: 1.35 ns [1.21 ns, 1.41 ns] | Encode: 1.5 ns [1.33 ns, 1.66 ns]<br>Decode: 1.19 ns [1.17 ns, 1.29 ns] | Encode: 1.31 ns [1.14 ns, 1.42 ns]<br>Decode: 1.38 ns [1.17 ns, 1.42 ns] | Encode: 2.53 ns [2.32 ns, 2.57 ns]<br>Decode: 2.76 ns [2.33 ns, 2.86 ns] | Encode: —<br>Decode: — |
| 8 B | Encode: 24.8 ns [22.2 ns, 26.4 ns]<br>Decode: 14.9 ns [14.3 ns, 17.3 ns] | Encode: 25.1 ns [22.5 ns, 26.2 ns]<br>Decode: 14.9 ns [14.4 ns, 15.6 ns] | Encode: 24.8 ns [22.2 ns, 26.2 ns]<br>Decode: 14.9 ns [14.5 ns, 17.1 ns] | Encode: 79.3 ns [72.9 ns, 88.9 ns]<br>Decode: 27.9 ns [25.8 ns, 29.3 ns] | Encode: —<br>Decode: — |
| 16 B | Encode: 38.4 ns [33.8 ns, 40 ns]<br>Decode: 21.4 ns [21 ns, 22.8 ns] | Encode: 37.3 ns [34.1 ns, 40.7 ns]<br>Decode: 21.4 ns [21 ns, 22.6 ns] | Encode: 36.8 ns [34.6 ns, 38.8 ns]<br>Decode: 21.5 ns [21.2 ns, 23.3 ns] | Encode: 222 ns [207 ns, 237 ns]<br>Decode: 84.9 ns [82.4 ns, 89.9 ns] | Encode: —<br>Decode: — |
| 21 B | Encode: 39 ns [35 ns, 42.7 ns]<br>Decode: 24.7 ns [23.9 ns, 27.3 ns] | Encode: 37.1 ns [34.6 ns, 41.8 ns]<br>Decode: 24.6 ns [23.8 ns, 26.9 ns] | Encode: 36.9 ns [34.6 ns, 42.1 ns]<br>Decode: 24.8 ns [23.7 ns, 27.2 ns] | Encode: 360 ns [335 ns, 393 ns]<br>Decode: 132 ns [126 ns, 146 ns] | Encode: —<br>Decode: — |
| 22 B | Encode: 41.8 ns [36.9 ns, 45.6 ns]<br>Decode: 31.5 ns [30.1 ns, 33.6 ns] | Encode: 40.2 ns [36.4 ns, 42.4 ns]<br>Decode: 32.1 ns [31.1 ns, 34.1 ns] | Encode: 38.5 ns [36.4 ns, 43.9 ns]<br>Decode: 32.1 ns [30.5 ns, 35.7 ns] | Encode: 432 ns [404 ns, 465 ns]<br>Decode: 155 ns [147 ns, 162 ns] | Encode: —<br>Decode: — |
| 23 B | Encode: 45.6 ns [43 ns, 51.7 ns]<br>Decode: 32.5 ns [31 ns, 34.3 ns] | Encode: 47.4 ns [43 ns, 51.2 ns]<br>Decode: 32.9 ns [31.7 ns, 35 ns] | Encode: 46 ns [43 ns, 50.9 ns]<br>Decode: 33.2 ns [32.1 ns, 39 ns] | Encode: 458 ns [426 ns, 502 ns]<br>Decode: 170 ns [162 ns, 180 ns] | Encode: —<br>Decode: — |
| 31 B | Encode: 65.1 ns [59.8 ns, 69 ns]<br>Decode: 42.3 ns [41.7 ns, 45 ns] | Encode: 63.9 ns [58.9 ns, 70.5 ns]<br>Decode: 43.2 ns [41.9 ns, 45.6 ns] | Encode: 65.4 ns [59.5 ns, 69.8 ns]<br>Decode: 43.8 ns [41.8 ns, 54.2 ns] | Encode: 792 ns [754 ns, 854 ns]<br>Decode: 332 ns [303 ns, 350 ns] | Encode: —<br>Decode: — |
| 32 B | Encode: 24.4 ns [23 ns, 26.1 ns]<br>Decode: 38.8 ns [37.9 ns, 40.2 ns] | Encode: 24.6 ns [23.1 ns, 25.7 ns]<br>Decode: 39.2 ns [38 ns, 41.5 ns] | Encode: 24.8 ns [23.1 ns, 25.6 ns]<br>Decode: 39.2 ns [37.8 ns, 49.5 ns] | Encode: 870 ns [810 ns, 941 ns]<br>Decode: 345 ns [325 ns, 364 ns] | Encode: 34.5 ns [32.3 ns, 36.7 ns]<br>Decode: 33.1 ns [32.2 ns, 34.7 ns] |
| 33 B | Encode: 66.2 ns [60 ns, 69.5 ns]<br>Decode: 39.2 ns [38.5 ns, 41.6 ns] | Encode: 64.8 ns [61.8 ns, 70.3 ns]<br>Decode: 39.2 ns [38.5 ns, 42.1 ns] | Encode: 64.1 ns [60.7 ns, 69.2 ns]<br>Decode: 39.5 ns [38.3 ns, 47.1 ns] | Encode: 860 ns [816 ns, 912 ns]<br>Decode: 370 ns [328 ns, 400 ns] | Encode: —<br>Decode: — |
| 52 B | Encode: 105 ns [97.1 ns, 111 ns]<br>Decode: 65.4 ns [63.9 ns, 70.4 ns] | Encode: 50.2 ns [48.1 ns, 53.3 ns]<br>Decode: 66.4 ns [64.8 ns, 70.8 ns] | Encode: 103 ns [95.8 ns, 111 ns]<br>Decode: 67.3 ns [65.9 ns, 76.1 ns] | Encode: 2.13 µs [2.02 µs, 2.26 µs]<br>Decode: 904 ns [875 ns, 986 ns] | Encode: —<br>Decode: — |
| 63 B | Encode: 135 ns [124 ns, 144 ns]<br>Decode: 77.7 ns [76.4 ns, 92 ns] | Encode: 56.9 ns [55.3 ns, 59.4 ns]<br>Decode: 76.3 ns [73.9 ns, 84 ns] | Encode: 129 ns [122 ns, 137 ns]<br>Decode: 78.2 ns [74.7 ns, 82.1 ns] | Encode: 3.21 µs [3.1 µs, 3.36 µs]<br>Decode: 1.23 µs [1.14 µs, 1.31 µs] | Encode: —<br>Decode: — |
| 64 B | Encode: 25.5 ns [25.2 ns, 26.6 ns]<br>Decode: 73.5 ns [72.5 ns, 90.4 ns] | Encode: 25.6 ns [25.2 ns, 27.2 ns]<br>Decode: 73.8 ns | Encode: 25.5 ns [25.2 ns, 27.2 ns]<br>Decode: 73.8 ns [72.9 ns, 82.1 ns] | Encode: 3.31 µs [3.12 µs, 3.47 µs]<br>Decode: 1.23 µs [1.17 µs, 1.26 µs] | Encode: 79.1 ns [74.5 ns, 90.8 ns]<br>Decode: 99.6 ns [97.1 ns, 101 ns] |
| 65 B | Encode: 128 ns [121 ns, 137 ns]<br>Decode: 73.1 ns [71.9 ns, 74.6 ns] | Encode: 76.6 ns [74.4 ns, 83.6 ns]<br>Decode: 73.5 ns [72.5 ns, 74.8 ns] | Encode: 125 ns [122 ns, 137 ns]<br>Decode: 73.5 ns [72.7 ns, 79.9 ns] | Encode: 3.48 µs [3.31 µs, 3.55 µs]<br>Decode: 1.29 µs [1.21 µs, 1.31 µs] | Encode: —<br>Decode: — |
| 128 B | Encode: 123 ns [118 ns, 125 ns]<br>Decode: 158 ns [154 ns, 164 ns] | Encode: 122 ns [117 ns, 125 ns]<br>Decode: 156 ns [153 ns, 161 ns] | Encode: 296 ns [283 ns, 309 ns]<br>Decode: 160 ns [157 ns, 165 ns] | Encode: 14.4 µs [13.5 µs, 14.8 µs]<br>Decode: 4.91 µs [4.8 µs, 5.09 µs] | Encode: —<br>Decode: — |
| 256 B | Encode: 362 ns [354 ns, 369 ns]<br>Decode: 357 ns [352 ns, 365 ns] | Encode: 244 ns [237 ns, 249 ns]<br>Decode: 356 ns | Encode: 783 ns [740 ns, 809 ns]<br>Decode: 361 ns [353 ns, 372 ns] | Encode: 60.4 µs [58.6 µs, 63.5 µs]<br>Decode: 19.9 µs [19.3 µs, 20.2 µs] | Encode: —<br>Decode: — |
| 512 B | Encode: 1.11 µs [1.08 µs, 1.12 µs]<br>Decode: 909 ns [890 ns, 939 ns] | Encode: 590 ns<br>Decode: 522 ns | Encode: 2.37 µs [2.34 µs, 2.49 µs]<br>Decode: 908 ns | Encode: 247 µs [234 µs, 250 µs]<br>Decode: 81.1 µs [77.4 µs, 81.9 µs] | Encode: —<br>Decode: — |
| 1 KiB | Encode: 3.48 µs [3.38 µs, 3.56 µs]<br>Decode: 2.57 µs [2.5 µs, 2.62 µs] | Encode: 1.98 µs<br>Decode: 1.66 µs [1.64 µs, 1.7 µs] | Encode: 8.03 µs [7.73 µs, 8.22 µs]<br>Decode: 2.59 µs [2.52 µs, 2.87 µs] | Encode: 968 µs [932 µs, 1 ms]<br>Decode: 330 µs [312 µs, 336 µs] | Encode: —<br>Decode: — |
| 1,504 B | Encode: 6.88 µs [6.66 µs, 6.95 µs]<br>Decode: 4.88 µs [4.77 µs, 4.93 µs] | Encode: 4.01 µs<br>Decode: 3.44 µs | Encode: 16.1 µs [15.8 µs, 16.6 µs]<br>Decode: 4.88 µs [4.8 µs, 5.12 µs] | Encode: 2.1 ms [2.02 ms, 2.18 ms]<br>Decode: 698 µs [678 µs, 721 µs] | Encode: —<br>Decode: — |
| 1,875 B | Encode: 10.6 µs [10.2 µs, 10.7 µs]<br>Decode: 7.07 µs [6.89 µs, 7.13 µs] | Encode: 6 µs [5.85 µs, 6.18 µs]<br>Decode: 5.11 µs | Encode: 24.6 µs [23.8 µs, 24.9 µs]<br>Decode: 7.09 µs [6.95 µs, 7.57 µs] | Encode: 3.38 ms [3.18 ms, 3.43 ms]<br>Decode: 1.08 ms [1.07 ms, 1.12 ms] | Encode: —<br>Decode: — |
| 2 KiB | Encode: 11.7 µs [11.3 µs, 11.8 µs]<br>Decode: 8.32 µs [8.14 µs, 8.43 µs] | Encode: 6.93 µs<br>Decode: 6.02 µs | Encode: 28.8 µs [28.5 µs, 29.4 µs]<br>Decode: 8.35 µs [8.24 µs, 8.53 µs] | Encode: 3.86 ms [3.77 ms, 4.09 ms]<br>Decode: 1.32 ms [1.26 ms, 1.34 ms] | Encode: —<br>Decode: — |
| 4 KiB | Encode: 41.5 µs [41 µs, 42.6 µs]<br>Decode: 29.5 µs [28.5 µs, 29.9 µs] | Encode: 29.7 µs [28.8 µs, 30.1 µs]<br>Decode: 25.6 µs [24.8 µs, 26.4 µs] | Encode: 106 µs [105 µs, 108 µs]<br>Decode: 29.6 µs [28.9 µs, 29.9 µs] | Encode: 15.8 ms [15.1 ms, 16.4 ms]<br>Decode: 5.37 ms [5.09 ms, 5.41 ms] | Encode: —<br>Decode: — |
| 8 KiB | Encode: 143 µs [140 µs, 146 µs]<br>Decode: 77.2 µs [75.7 µs, 78.7 µs] | Encode: 126 µs [117 µs, 132 µs]<br>Decode: 69.8 µs [68.8 µs, 71.1 µs] | Encode: 411 µs [403 µs, 417 µs]<br>Decode: 109 µs [106 µs, 110 µs] | Encode: 62.8 ms [60.4 ms, 65.4 ms]<br>Decode: 21.1 ms [20.2 ms, 21.8 ms] | Encode: —<br>Decode: — |
| 16 KiB | Encode: 325 µs [318 µs, 340 µs]<br>Decode: 188 µs [185 µs, 200 µs] | Encode: 322 µs [314 µs, 349 µs]<br>Decode: 172 µs | Encode: 1.65 ms [1.62 ms, 1.7 ms]<br>Decode: 414 µs | Encode: 255 ms [249 ms, 273 ms]<br>Decode: 84.5 ms | Encode: —<br>Decode: — |
| 24 KiB | Encode: 488 µs [484 µs, 504 µs]<br>Decode: 314 µs [306 µs, 318 µs] | Encode: 481 µs<br>Decode: 290 µs [288 µs, 308 µs] | Encode: 3.63 ms [3.61 ms, 3.79 ms]<br>Decode: 915 µs [897 µs, 934 µs] | Encode: 571 ms [558 ms, 587 ms]<br>Decode: 192 ms [184 ms, 194 ms] | Encode: —<br>Decode: — |
| 28 KiB | Encode: 517 µs [511 µs, 541 µs]<br>Decode: 382 µs [366 µs, 389 µs] | Encode: 514 µs<br>Decode: 353 µs | Encode: 4.93 ms<br>Decode: 1.24 ms | Encode: 766 ms [746 ms, 792 ms]<br>Decode: 256 ms [248 ms, 263 ms] | Encode: —<br>Decode: — |
| 32 KiB | Encode: 712 µs<br>Decode: 434 µs [426 µs, 439 µs] | Encode: 703 µs [692 µs, 715 µs]<br>Decode: 405 µs | Encode: 6.41 ms [6.24 ms, 6.57 ms]<br>Decode: 1.61 ms [1.58 ms, 1.62 ms] | Encode: 1000 ms [973 ms, 1.03 s]<br>Decode: 334 ms [323 ms, 345 ms] | Encode: —<br>Decode: — |
| 36 KiB | Encode: 809 µs [790 µs, 829 µs]<br>Decode: 537 µs [522 µs, 564 µs] | Encode: 809 µs [789 µs, 820 µs]<br>Decode: 506 µs [501 µs, 601 µs] | Encode: 8 ms [7.87 ms, 8.24 ms]<br>Decode: 2.03 ms [1.97 ms, 2.22 ms] | Encode: 1.27 s [1.23 s, 1.32 s]<br>Decode: 428 ms [413 ms, 436 ms] | Encode: —<br>Decode: — |
| 48 KiB | Encode: 1.08 ms [1.06 ms, 1.09 ms]<br>Decode: 713 µs [704 µs, 738 µs] | Encode: 1.07 ms [1.05 ms, 1.09 ms]<br>Decode: 680 µs | Encode: 14.3 ms [14 ms, 14.5 ms]<br>Decode: 3.56 ms [3.49 ms, 3.63 ms] | Encode: 2.25 s [2.19 s, 2.33 s]<br>Decode: 740 ms [730 ms, 782 ms] | Encode: —<br>Decode: — |
| 64 KiB | Encode: 1.56 ms [1.52 ms, 1.62 ms]<br>Decode: 1.01 ms [976 µs, 1.07 ms] | Encode: 1.55 ms<br>Decode: 948 µs | Encode: 25.4 ms [24.9 ms, 26.1 ms]<br>Decode: 6.33 ms [6.18 ms, 6.48 ms] | Encode: 3.97 s [3.89 s, 4.17 s]<br>Decode: 1.31 s [1.29 s, 1.38 s] | Encode: —<br>Decode: — |
| 128 KiB | Encode: 3.47 ms [3.42 ms, 3.54 ms]<br>Decode: 2.28 ms [2.23 ms, 2.48 ms] | Encode: 3.46 ms [3.38 ms, 3.51 ms]<br>Decode: 2.18 ms [2.15 ms, 2.25 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 144 KiB | Encode: 3.98 ms [3.9 ms, 4.9 ms]<br>Decode: 2.82 ms [2.73 ms, 2.95 ms] | Encode: 3.96 ms [3.87 ms, 4.06 ms]<br>Decode: 2.73 ms [2.64 ms, 3.47 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 256 KiB | Encode: 7.73 ms [7.55 ms, 7.83 ms]<br>Decode: 5.25 ms [5.14 ms, 5.32 ms] | Encode: 7.73 ms [7.57 ms, 7.81 ms]<br>Decode: 5.01 ms | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 512 KiB | Encode: 16.9 ms<br>Decode: 11.6 ms [11.5 ms, 12.7 ms] | Encode: 16.9 ms<br>Decode: 11.2 ms [11.2 ms, 11.9 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 1 MiB | Encode: 36.6 ms [36.4 ms, 37.9 ms]<br>Decode: 26.3 ms [25.7 ms, 27.4 ms] | Encode: 36.6 ms [36.4 ms, 37.9 ms]<br>Decode: 25.4 ms [25.1 ms, 26.4 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 2 MiB | Encode: 80.5 ms<br>Decode: 58.5 ms [57.5 ms, 60 ms] | Encode: 79.9 ms [79.6 ms, 82.8 ms]<br>Decode: 56.7 ms [56 ms, 58.1 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 4 MiB | Encode: 176 ms [174 ms, 201 ms]<br>Decode: 128 ms | Encode: 176 ms [173 ms, 196 ms]<br>Decode: 126 ms [124 ms, 130 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |

</details>

<details>
<summary>AMD EPYC 9B45 (GCP, generic x86-64) / fat LTO</summary>

| Payload | Auto | Auto + cache | No allocation | bs58 | five8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0 B | Encode: 2.52 ns; heap 0 B<br>Decode: 1.88 ns; heap 0 B | Encode: 2.54 ns; heap 0 B<br>Decode: 1.99 ns; heap 0 B | Encode: 2.54 ns<br>Decode: 1.94 ns [1.94 ns, 2 ns] | Encode: 1.57 ns<br>Decode: 1.82 ns | Encode: —<br>Decode: — |
| 1 B | Encode: 2.32 ns; heap 0 B<br>Decode: 2.08 ns; heap 0 B | Encode: 2.32 ns; heap 0 B<br>Decode: 2.18 ns [2.18 ns, 2.44 ns]; heap 0 B | Encode: 2.46 ns<br>Decode: 2.2 ns | Encode: 2.91 ns<br>Decode: 2.66 ns | Encode: —<br>Decode: — |
| 8 B | Encode: 19 ns; heap 0 B<br>Decode: 9.94 ns; heap 0 B | Encode: 19.1 ns; heap 0 B<br>Decode: 9.46 ns [9.44 ns, 10.6 ns]; heap 0 B | Encode: 20.6 ns<br>Decode: 9.53 ns | Encode: 59.3 ns<br>Decode: 36.2 ns [36.2 ns, 37.5 ns] | Encode: —<br>Decode: — |
| 16 B | Encode: 25.6 ns; heap 0 B<br>Decode: 14.2 ns [14.2 ns, 15.1 ns]; heap 0 B | Encode: 25.6 ns [25.6 ns, 26.9 ns]; heap 0 B<br>Decode: 15.2 ns [13.7 ns, 16.5 ns]; heap 0 B | Encode: 28.5 ns<br>Decode: 13.8 ns [13.8 ns, 14.9 ns] | Encode: 212 ns<br>Decode: 97.7 ns | Encode: —<br>Decode: — |
| 21 B | Encode: 28 ns; heap 0 B<br>Decode: 18 ns; heap 0 B | Encode: 28 ns; heap 0 B<br>Decode: 17.8 ns [17.8 ns, 21.2 ns]; heap 0 B | Encode: 32.1 ns<br>Decode: 18.1 ns | Encode: 348 ns<br>Decode: 146 ns | Encode: —<br>Decode: — |
| 22 B | Encode: 30.7 ns; heap 0 B<br>Decode: 19.1 ns; heap 0 B | Encode: 30.7 ns; heap 0 B<br>Decode: 18.9 ns [18.9 ns, 21.8 ns]; heap 0 B | Encode: 35.5 ns<br>Decode: 19.1 ns | Encode: 408 ns<br>Decode: 165 ns | Encode: —<br>Decode: — |
| 23 B | Encode: 36.7 ns; heap 0 B<br>Decode: 20.6 ns; heap 0 B | Encode: 36.7 ns; heap 0 B<br>Decode: 20.6 ns [20.6 ns, 23.1 ns]; heap 0 B | Encode: 41.4 ns<br>Decode: 20.6 ns | Encode: 428 ns<br>Decode: 173 ns | Encode: —<br>Decode: — |
| 31 B | Encode: 43.5 ns; heap 0 B<br>Decode: 25.4 ns; heap 0 B | Encode: 43.5 ns; heap 0 B<br>Decode: 25.7 ns [25.3 ns, 27.6 ns]; heap 0 B | Encode: 47.5 ns<br>Decode: 25.3 ns | Encode: 840 ns<br>Decode: 308 ns | Encode: —<br>Decode: — |
| 32 B | Encode: 30 ns; heap 0 B<br>Decode: 23.9 ns; heap 0 B | Encode: 30 ns; heap 0 B<br>Decode: 23.5 ns [23.4 ns, 25.2 ns]; heap 0 B | Encode: 30.1 ns<br>Decode: 22.9 ns | Encode: 900 ns<br>Decode: 321 ns | Encode: 54.7 ns<br>Decode: 48.6 ns |
| 33 B | Encode: 43.2 ns; heap 0 B<br>Decode: 24.9 ns; heap 0 B | Encode: 43.4 ns; heap 0 B<br>Decode: 24.6 ns [24.6 ns, 26.3 ns]; heap 0 B | Encode: 47.4 ns<br>Decode: 24.8 ns | Encode: 944 ns<br>Decode: 336 ns | Encode: —<br>Decode: — |
| 52 B | Encode: 82.9 ns; heap 0 B<br>Decode: 40.6 ns; heap 0 B | Encode: 76.4 ns; heap 47 KiB<br>Decode: 40 ns [40 ns, 42.5 ns]; heap 0 B | Encode: 94.4 ns<br>Decode: 39.9 ns | Encode: 2.53 µs<br>Decode: 825 ns | Encode: —<br>Decode: — |
| 63 B | Encode: 103 ns; heap 0 B<br>Decode: 48.1 ns; heap 0 B | Encode: 86.2 ns; heap 47 KiB<br>Decode: 48.6 ns [47.6 ns, 50.3 ns]; heap 0 B | Encode: 113 ns<br>Decode: 47.7 ns | Encode: 3.79 µs<br>Decode: 1.22 µs | Encode: —<br>Decode: — |
| 64 B | Encode: 31.6 ns [31.5 ns, 36.1 ns]; heap 0 B<br>Decode: 44.8 ns [44.7 ns, 46.2 ns]; heap 0 B | Encode: 31.8 ns [31.6 ns, 34.8 ns]; heap 0 B<br>Decode: 44.9 ns [44.2 ns, 46.3 ns]; heap 0 B | Encode: 31.8 ns<br>Decode: 44.3 ns [44.2 ns, 46 ns] | Encode: 3.87 µs<br>Decode: 1.24 µs | Encode: 115 ns<br>Decode: 128 ns |
| 65 B | Encode: 106 ns; heap 0 B<br>Decode: 47.3 ns; heap 0 B | Encode: 100 ns; heap 47 KiB<br>Decode: 45.5 ns [45.4 ns, 48.4 ns]; heap 0 B | Encode: 119 ns<br>Decode: 47.7 ns | Encode: 4.04 µs<br>Decode: 1.29 µs | Encode: —<br>Decode: — |
| 128 B | Encode: 197 ns [189 ns, 203 ns]; heap 0 B<br>Decode: 105 ns; heap 0 B | Encode: 163 ns; heap 47 KiB<br>Decode: 104 ns; heap 0 B | Encode: 332 ns<br>Decode: 104 ns | Encode: 16.7 µs<br>Decode: 5.24 µs | Encode: —<br>Decode: — |
| 256 B | Encode: 541 ns [530 ns, 552 ns]; heap 0 B<br>Decode: 270 ns; heap 0 B | Encode: 388 ns; heap 47 KiB<br>Decode: 269 ns; heap 0 B | Encode: 1.12 µs<br>Decode: 269 ns | Encode: 69.7 µs<br>Decode: 22.1 µs | Encode: —<br>Decode: — |
| 512 B | Encode: 1.58 µs [1.57 µs, 1.62 µs]; heap 0 B<br>Decode: 836 ns; heap 0 B | Encode: 1.08 µs; heap 47 KiB<br>Decode: 834 ns; heap 0 B | Encode: 4.11 µs [4.08 µs, 4.24 µs]<br>Decode: 837 ns | Encode: 281 µs<br>Decode: 93.4 µs | Encode: —<br>Decode: — |
| 1 KiB | Encode: 4.73 µs; heap 0 B<br>Decode: 2.54 µs; heap 5.27 KiB | Encode: 3.32 µs; heap 182 KiB<br>Decode: 2.34 µs; heap 154 KiB | Encode: 15.7 µs<br>Decode: 2.83 µs | Encode: 1.13 ms<br>Decode: 373 µs | Encode: —<br>Decode: — |
| 1,504 B | Encode: 9.14 µs; heap 0 B<br>Decode: 4.35 µs; heap 7.5 KiB | Encode: 6.78 µs; heap 712 KiB<br>Decode: 5.05 µs; heap 602 KiB | Encode: 33.6 µs<br>Decode: 5.77 µs | Encode: 2.43 ms<br>Decode: 799 µs | Encode: —<br>Decode: — |
| 1,875 B | Encode: 13.8 µs; heap 0 B<br>Decode: 5.42 µs; heap 9.53 KiB | Encode: 10.1 µs; heap 712 KiB<br>Decode: 7.63 µs; heap 602 KiB | Encode: 51.5 µs<br>Decode: 8.7 µs | Encode: 3.78 ms<br>Decode: 1.24 ms | Encode: —<br>Decode: — |
| 2 KiB | Encode: 15.2 µs; heap 0 B<br>Decode: 6.08 µs; heap 10.2 KiB | Encode: 11.7 µs [11.7 µs, 12 µs]; heap 712 KiB<br>Decode: 8.91 µs; heap 602 KiB | Encode: 61.5 µs<br>Decode: 10.4 µs | Encode: 4.51 ms<br>Decode: 1.48 ms | Encode: —<br>Decode: — |
| 4 KiB | Encode: 53.3 µs; heap 0 B<br>Decode: 15.7 µs; heap 20 KiB | Encode: 39.5 µs; heap 89.5 KiB<br>Decode: 15.8 µs; heap 26.3 KiB | Encode: 241 µs<br>Decode: 40.4 µs | Encode: 18 ms<br>Decode: 5.87 ms | Encode: —<br>Decode: — |
| 8 KiB | Encode: 136 µs; heap 87.1 KiB<br>Decode: 45.1 µs; heap 51.8 KiB | Encode: 112 µs; heap 130 KiB<br>Decode: 44.8 µs; heap 51.8 KiB | Encode: 957 µs [956 µs, 1 ms]<br>Decode: 157 µs | Encode: 72.1 ms<br>Decode: 23.4 ms | Encode: —<br>Decode: — |
| 16 KiB | Encode: 414 µs; heap 173 KiB<br>Decode: 134 µs; heap 103 KiB | Encode: 349 µs; heap 212 KiB<br>Decode: 134 µs; heap 103 KiB | Encode: 3.81 ms<br>Decode: 615 µs | Encode: 288 ms<br>Decode: 93.1 ms | Encode: —<br>Decode: — |
| 24 KiB | Encode: 785 µs; heap 248 KiB<br>Decode: 262 µs; heap 149 KiB | Encode: 709 µs; heap 476 KiB<br>Decode: 264 µs; heap 209 KiB | Encode: 8.55 ms<br>Decode: 1.37 ms | Encode: 649 ms<br>Decode: 209 ms | Encode: —<br>Decode: — |
| 28 KiB | Encode: 575 µs; heap 269 KiB<br>Decode: 350 µs; heap 195 KiB | Encode: 561 µs; heap 269 KiB<br>Decode: 336 µs; heap 257 KiB | Encode: 11.7 ms [11.6 ms, 12.2 ms]<br>Decode: 1.86 ms | Encode: 883 ms<br>Decode: 285 ms | Encode: —<br>Decode: — |
| 32 KiB | Encode: 879 µs [875 µs, 922 µs]; heap 346 KiB<br>Decode: 406 µs; heap 204 KiB | Encode: 816 µs; heap 346 KiB<br>Decode: 379 µs; heap 268 KiB | Encode: 15.2 ms<br>Decode: 2.42 ms | Encode: 1.15 s<br>Decode: 372 ms | Encode: —<br>Decode: — |
| 36 KiB | Encode: 950 µs [949 µs, 998 µs]; heap 371 KiB<br>Decode: 521 µs; heap 238 KiB | Encode: 922 µs; heap 371 KiB<br>Decode: 486 µs; heap 352 KiB | Encode: 19.1 ms [19 ms, 21 ms]<br>Decode: 3.06 ms | Encode: 1.46 s<br>Decode: 471 ms | Encode: —<br>Decode: — |
| 48 KiB | Encode: 1.29 ms [1.28 ms, 1.32 ms]; heap 472 KiB<br>Decode: 755 µs; heap 417 KiB | Encode: 1.26 ms; heap 472 KiB<br>Decode: 724 µs; heap 434 KiB | Encode: 34.2 ms<br>Decode: 5.43 ms | Encode: 2.6 s<br>Decode: 836 ms | Encode: —<br>Decode: — |
| 64 KiB | Encode: 1.93 ms [1.93 ms, 2.03 ms]; heap 691 KiB<br>Decode: 897 µs; heap 536 KiB | Encode: 1.79 ms; heap 691 KiB<br>Decode: 819 µs; heap 536 KiB | Encode: 61 ms<br>Decode: 9.65 ms | Encode: 4.61 s<br>Decode: 1.49 s | Encode: —<br>Decode: — |
| 128 KiB | Encode: 4.04 ms [4.02 ms, 4.21 ms]; heap 1.16 MiB<br>Decode: 2.05 ms; heap 1.05 MiB | Encode: 3.96 ms; heap 1.16 MiB<br>Decode: 1.9 ms; heap 1.05 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 144 KiB | Encode: 4.5 ms [4.49 ms, 4.71 ms]; heap 1.26 MiB<br>Decode: 2.52 ms; heap 1.35 MiB | Encode: 4.45 ms; heap 1.26 MiB<br>Decode: 2.34 ms; heap 1.44 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 256 KiB | Encode: 8.78 ms [8.76 ms, 9.14 ms]; heap 2.13 MiB<br>Decode: 4.66 ms; heap 1.9 MiB | Encode: 8.69 ms; heap 2.13 MiB<br>Decode: 4.43 ms; heap 1.93 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 512 KiB | Encode: 19 ms [18.9 ms, 19.6 ms]; heap 4.08 MiB<br>Decode: 10.4 ms; heap 3.67 MiB | Encode: 18.8 ms; heap 4.08 MiB<br>Decode: 10 ms; heap 3.72 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 1 MiB | Encode: 41.1 ms [41 ms, 42.5 ms]; heap 7.97 MiB<br>Decode: 23.4 ms; heap 7.25 MiB | Encode: 40.9 ms; heap 7.97 MiB<br>Decode: 22.7 ms; heap 7.29 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 2 MiB | Encode: 89.4 ms [88.8 ms, 91.9 ms]; heap 15.7 MiB<br>Decode: 51.8 ms; heap 14.4 MiB | Encode: 89.1 ms; heap 15.7 MiB<br>Decode: 50.5 ms; heap 14.4 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 4 MiB | Encode: 192 ms [191 ms, 198 ms]; heap 31.3 MiB<br>Decode: 115 ms; heap 28.7 MiB | Encode: 192 ms; heap 31.3 MiB<br>Decode: 112 ms; heap 28.7 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |

</details>

<details>
<summary>AMD EPYC 9B45 (GCP, generic x86-64) / off LTO</summary>

| Payload | Auto | Auto + cache | No allocation | bs58 | five8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0 B | Encode: 1.46 ns<br>Decode: 1.75 ns | Encode: 1.7 ns [1.69 ns, 1.94 ns]<br>Decode: 1.76 ns | Encode: 1.46 ns [1.45 ns, 1.94 ns]<br>Decode: 1.32 ns [1.31 ns, 1.39 ns] | Encode: 2.19 ns<br>Decode: 2.81 ns | Encode: —<br>Decode: — |
| 1 B | Encode: 1.7 ns<br>Decode: 2.03 ns [2.02 ns, 2.2 ns] | Encode: 2.19 ns<br>Decode: 2.03 ns | Encode: 1.7 ns [1.69 ns, 1.95 ns]<br>Decode: 1.7 ns | Encode: 3.69 ns [3.65 ns, 3.76 ns]<br>Decode: 3.82 ns [3.79 ns, 3.97 ns] | Encode: —<br>Decode: — |
| 8 B | Encode: 18.8 ns<br>Decode: 22.8 ns | Encode: 31.9 ns<br>Decode: 22.7 ns | Encode: 32.2 ns<br>Decode: 22.1 ns | Encode: 60.2 ns<br>Decode: 36.7 ns | Encode: —<br>Decode: — |
| 16 B | Encode: 30.6 ns<br>Decode: 34.8 ns | Encode: 47 ns<br>Decode: 34.7 ns [34.4 ns, 36.5 ns] | Encode: 52 ns<br>Decode: 34.6 ns | Encode: 212 ns<br>Decode: 99.6 ns | Encode: —<br>Decode: — |
| 21 B | Encode: 31.6 ns<br>Decode: 38.2 ns | Encode: 48.5 ns<br>Decode: 38 ns [37.8 ns, 39.8 ns] | Encode: 52 ns [51.8 ns, 53.6 ns]<br>Decode: 37.5 ns | Encode: 347 ns<br>Decode: 147 ns | Encode: —<br>Decode: — |
| 22 B | Encode: 35.8 ns<br>Decode: 59.4 ns [54.1 ns, 61.5 ns] | Encode: 51.7 ns<br>Decode: 60.1 ns [49.3 ns, 62.5 ns] | Encode: 56.3 ns<br>Decode: 54.9 ns [50.6 ns, 59.1 ns] | Encode: 407 ns<br>Decode: 167 ns | Encode: —<br>Decode: — |
| 23 B | Encode: 40.7 ns<br>Decode: 51 ns | Encode: 63.4 ns<br>Decode: 51.2 ns [50.9 ns, 52.9 ns] | Encode: 67.6 ns<br>Decode: 50.9 ns | Encode: 428 ns<br>Decode: 174 ns | Encode: —<br>Decode: — |
| 31 B | Encode: 54.9 ns<br>Decode: 66 ns | Encode: 82.2 ns<br>Decode: 66 ns [65.1 ns, 67.6 ns] | Encode: 88.2 ns<br>Decode: 65.2 ns | Encode: 838 ns<br>Decode: 308 ns | Encode: —<br>Decode: — |
| 32 B | Encode: 35 ns [34.1 ns, 35.9 ns]<br>Decode: 62.1 ns | Encode: 35.4 ns [34.5 ns, 37.3 ns]<br>Decode: 61.4 ns | Encode: 35.1 ns [34.1 ns, 36 ns]<br>Decode: 60.8 ns | Encode: 898 ns<br>Decode: 322 ns | Encode: 54.8 ns<br>Decode: 47.3 ns |
| 33 B | Encode: 54 ns<br>Decode: 61.9 ns | Encode: 83 ns<br>Decode: 61.4 ns | Encode: 87.5 ns<br>Decode: 60.6 ns | Encode: 942 ns<br>Decode: 337 ns | Encode: —<br>Decode: — |
| 52 B | Encode: 101 ns<br>Decode: 107 ns | Encode: 83.3 ns<br>Decode: 106 ns | Encode: 157 ns<br>Decode: 105 ns | Encode: 2.52 µs<br>Decode: 824 ns | Encode: —<br>Decode: — |
| 63 B | Encode: 124 ns<br>Decode: 124 ns | Encode: 92.9 ns<br>Decode: 123 ns | Encode: 190 ns<br>Decode: 122 ns [121 ns, 130 ns] | Encode: 3.78 µs<br>Decode: 1.22 µs | Encode: —<br>Decode: — |
| 64 B | Encode: 31.1 ns<br>Decode: 120 ns | Encode: 31.9 ns [31.8 ns, 39.2 ns]<br>Decode: 119 ns [119 ns, 128 ns] | Encode: 31.2 ns<br>Decode: 118 ns [118 ns, 127 ns] | Encode: 3.86 µs<br>Decode: 1.24 µs | Encode: 115 ns<br>Decode: 120 ns |
| 65 B | Encode: 129 ns<br>Decode: 119 ns | Encode: 109 ns<br>Decode: 119 ns [118 ns, 126 ns] | Encode: 192 ns<br>Decode: 118 ns | Encode: 4.03 µs<br>Decode: 1.29 µs | Encode: —<br>Decode: — |
| 128 B | Encode: 210 ns [206 ns, 214 ns]<br>Decode: 260 ns | Encode: 172 ns [171 ns, 179 ns]<br>Decode: 260 ns [260 ns, 269 ns] | Encode: 486 ns [484 ns, 507 ns]<br>Decode: 260 ns | Encode: 16.7 µs<br>Decode: 5.24 µs | Encode: —<br>Decode: — |
| 256 B | Encode: 588 ns<br>Decode: 596 ns | Encode: 399 ns [395 ns, 408 ns]<br>Decode: 601 ns | Encode: 1.4 µs [1.39 µs, 1.45 µs]<br>Decode: 598 ns | Encode: 70 µs<br>Decode: 21.9 µs | Encode: —<br>Decode: — |
| 512 B | Encode: 1.71 µs [1.69 µs, 1.76 µs]<br>Decode: 1.47 µs | Encode: 1.09 µs<br>Decode: 1.47 µs | Encode: 4.54 µs<br>Decode: 1.48 µs | Encode: 282 µs<br>Decode: 91.9 µs | Encode: —<br>Decode: — |
| 1 KiB | Encode: 5.01 µs<br>Decode: 4.01 µs | Encode: 3.39 µs<br>Decode: 2.39 µs | Encode: 16.2 µs<br>Decode: 4.11 µs | Encode: 1.13 ms<br>Decode: 370 µs | Encode: —<br>Decode: — |
| 1,504 B | Encode: 9.62 µs<br>Decode: 6.67 µs [6.55 µs, 6.78 µs] | Encode: 6.95 µs<br>Decode: 5.21 µs | Encode: 33.6 µs<br>Decode: 8.09 µs | Encode: 2.43 ms<br>Decode: 796 µs | Encode: —<br>Decode: — |
| 1,875 B | Encode: 14.5 µs<br>Decode: 8.27 µs | Encode: 10.4 µs<br>Decode: 7.86 µs | Encode: 51.4 µs<br>Decode: 11.9 µs | Encode: 3.78 ms<br>Decode: 1.23 ms | Encode: —<br>Decode: — |
| 2 KiB | Encode: 15.9 µs<br>Decode: 9.08 µs | Encode: 12 µs<br>Decode: 9.17 µs | Encode: 60.8 µs<br>Decode: 13.9 µs | Encode: 4.52 ms<br>Decode: 1.47 ms | Encode: —<br>Decode: — |
| 4 KiB | Encode: 55.2 µs<br>Decode: 21.9 µs | Encode: 40.1 µs<br>Decode: 21.9 µs | Encode: 234 µs<br>Decode: 48.3 µs | Encode: 18.1 ms<br>Decode: 5.85 ms | Encode: —<br>Decode: — |
| 8 KiB | Encode: 141 µs<br>Decode: 57.6 µs | Encode: 114 µs<br>Decode: 57.3 µs | Encode: 918 µs<br>Decode: 173 µs | Encode: 72.2 ms<br>Decode: 23.3 ms | Encode: —<br>Decode: — |
| 16 KiB | Encode: 425 µs<br>Decode: 160 µs | Encode: 352 µs<br>Decode: 159 µs | Encode: 3.63 ms<br>Decode: 643 µs | Encode: 289 ms<br>Decode: 93 ms | Encode: —<br>Decode: — |
| 24 KiB | Encode: 801 µs<br>Decode: 299 µs | Encode: 718 µs<br>Decode: 299 µs | Encode: 8.14 ms<br>Decode: 1.41 ms | Encode: 649 ms<br>Decode: 209 ms | Encode: —<br>Decode: — |
| 28 KiB | Encode: 602 µs<br>Decode: 394 µs | Encode: 585 µs<br>Decode: 381 µs | Encode: 11.1 ms<br>Decode: 1.9 ms | Encode: 885 ms<br>Decode: 285 ms | Encode: —<br>Decode: — |
| 32 KiB | Encode: 915 µs<br>Decode: 460 µs | Encode: 855 µs<br>Decode: 431 µs | Encode: 14.5 ms<br>Decode: 2.47 ms | Encode: 1.16 s<br>Decode: 372 ms | Encode: —<br>Decode: — |
| 36 KiB | Encode: 1 ms<br>Decode: 577 µs | Encode: 970 µs<br>Decode: 543 µs | Encode: 18.2 ms<br>Decode: 3.11 ms | Encode: 1.46 s<br>Decode: 471 ms | Encode: —<br>Decode: — |
| 48 KiB | Encode: 1.35 ms<br>Decode: 830 µs | Encode: 1.32 ms<br>Decode: 797 µs | Encode: 32.5 ms<br>Decode: 5.46 ms | Encode: 2.6 s<br>Decode: 838 ms | Encode: —<br>Decode: — |
| 64 KiB | Encode: 2.01 ms<br>Decode: 1 ms | Encode: 1.87 ms<br>Decode: 922 µs | Encode: 57.9 ms<br>Decode: 9.66 ms | Encode: 4.63 s<br>Decode: 1.49 s | Encode: —<br>Decode: — |
| 128 KiB | Encode: 4.17 ms<br>Decode: 2.26 ms | Encode: 4.1 ms<br>Decode: 2.11 ms | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 144 KiB | Encode: 4.7 ms<br>Decode: 2.75 ms | Encode: 4.64 ms<br>Decode: 2.57 ms | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 256 KiB | Encode: 9.07 ms<br>Decode: 5.06 ms [5.04 ms, 5.22 ms] | Encode: 8.99 ms [8.94 ms, 9.22 ms]<br>Decode: 4.83 ms [4.81 ms, 4.97 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 512 KiB | Encode: 19.5 ms<br>Decode: 11.2 ms [11.2 ms, 11.6 ms] | Encode: 19.4 ms<br>Decode: 10.8 ms [10.8 ms, 11.2 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 1 MiB | Encode: 42.1 ms [42 ms, 43.4 ms]<br>Decode: 25.1 ms [24.9 ms, 25.8 ms] | Encode: 42 ms [41.9 ms, 43.3 ms]<br>Decode: 24.3 ms [24.2 ms, 25 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 2 MiB | Encode: 91.4 ms [91.1 ms, 93.9 ms]<br>Decode: 55.1 ms [54.8 ms, 56.6 ms] | Encode: 91 ms [90.6 ms, 93.8 ms]<br>Decode: 53.8 ms [53.5 ms, 55.4 ms] | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 4 MiB | Encode: 196 ms [195 ms, 202 ms]<br>Decode: 122 ms | Encode: 195 ms [195 ms, 201 ms]<br>Decode: 119 ms | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |

</details>

<details>
<summary>Scalar WebAssembly on Apple M5 Pro (Node/V8) / fat LTO</summary>

| Payload | Auto | Auto + cache | No allocation | bs58 | five8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0 B | Encode: 1.9 ns [1.87 ns, 1.96 ns]; heap 0 B<br>Decode: 2.16 ns [2.04 ns, 2.21 ns]; heap 0 B | Encode: 1.8 ns [1.77 ns, 1.83 ns]; heap 0 B<br>Decode: 2.12 ns [2.02 ns, 2.21 ns]; heap 0 B | Encode: 1.76 ns<br>Decode: 2.14 ns [2.03 ns, 2.2 ns] | Encode: 1.83 ns [1.76 ns, 1.89 ns]<br>Decode: 1.87 ns [1.83 ns, 1.89 ns] | Encode: —<br>Decode: — |
| 1 B | Encode: 2.19 ns [2.1 ns, 2.24 ns]; heap 0 B<br>Decode: 2.41 ns [2.35 ns, 2.77 ns]; heap 0 B | Encode: 2.07 ns [2.02 ns, 2.17 ns]; heap 0 B<br>Decode: 2.64 ns [2.45 ns, 2.73 ns]; heap 0 B | Encode: 2.36 ns [2.28 ns, 2.46 ns]<br>Decode: 2.53 ns [2.46 ns, 2.57 ns] | Encode: 2.72 ns<br>Decode: 2.33 ns [2.27 ns, 2.35 ns] | Encode: —<br>Decode: — |
| 8 B | Encode: 13.8 ns; heap 0 B<br>Decode: 14.6 ns [14.3 ns, 14.9 ns]; heap 0 B | Encode: 13.3 ns [13.1 ns, 13.6 ns]; heap 0 B<br>Decode: 16.2 ns [15.7 ns, 17 ns]; heap 0 B | Encode: 19.1 ns [18.7 ns, 20.3 ns]<br>Decode: 16 ns [15.4 ns, 16.2 ns] | Encode: 43 ns [36.2 ns, 45.2 ns]<br>Decode: 22 ns [21.6 ns, 22.4 ns] | Encode: —<br>Decode: — |
| 16 B | Encode: 20.8 ns [19.9 ns, 21.1 ns]; heap 0 B<br>Decode: 22.9 ns [22.7 ns, 23.6 ns]; heap 0 B | Encode: 19.7 ns; heap 0 B<br>Decode: 24.2 ns [24 ns, 24.8 ns]; heap 0 B | Encode: 34.8 ns<br>Decode: 24.3 ns [24.1 ns, 25 ns] | Encode: 135 ns [134 ns, 146 ns]<br>Decode: 67.7 ns [65.9 ns, 70.4 ns] | Encode: —<br>Decode: — |
| 21 B | Encode: 27.2 ns [26.4 ns, 28 ns]; heap 0 B<br>Decode: 25.3 ns [25 ns, 25.9 ns]; heap 0 B | Encode: 25.7 ns [25.2 ns, 26.7 ns]; heap 0 B<br>Decode: 26.3 ns; heap 0 B | Encode: 40.3 ns<br>Decode: 26 ns | Encode: 217 ns [217 ns, 231 ns]<br>Decode: 99.8 ns | Encode: —<br>Decode: — |
| 22 B | Encode: 29.3 ns [28.4 ns, 30.6 ns]; heap 0 B<br>Decode: 25.8 ns [25.5 ns, 31 ns]; heap 0 B | Encode: 30.1 ns [29.7 ns, 30.6 ns]; heap 0 B<br>Decode: 28.3 ns [27.9 ns, 35.3 ns]; heap 0 B | Encode: 45.7 ns [45 ns, 46.4 ns]<br>Decode: 28.2 ns [27.4 ns, 33.3 ns] | Encode: 266 ns [257 ns, 277 ns]<br>Decode: 113 ns [111 ns, 135 ns] | Encode: —<br>Decode: — |
| 23 B | Encode: 33 ns [32.3 ns, 34.2 ns]; heap 0 B<br>Decode: 32.6 ns; heap 0 B | Encode: 33.8 ns [33.1 ns, 35.5 ns]; heap 0 B<br>Decode: 34.2 ns [33.5 ns, 34.7 ns]; heap 0 B | Encode: 51.3 ns [49.7 ns, 52.3 ns]<br>Decode: 34.1 ns [33.5 ns, 34.6 ns] | Encode: 272 ns [264 ns, 284 ns]<br>Decode: 118 ns [116 ns, 120 ns] | Encode: —<br>Decode: — |
| 31 B | Encode: 46.8 ns [46.4 ns, 49.1 ns]; heap 0 B<br>Decode: 47.6 ns [46.6 ns, 50 ns]; heap 0 B | Encode: 49.6 ns [48 ns, 52.5 ns]; heap 0 B<br>Decode: 50.1 ns [48 ns, 51 ns]; heap 0 B | Encode: 64.9 ns<br>Decode: 49.5 ns [48.9 ns, 50.6 ns] | Encode: 593 ns [579 ns, 598 ns]<br>Decode: 201 ns [197 ns, 208 ns] | Encode: —<br>Decode: — |
| 32 B | Encode: 24.9 ns [24.4 ns, 25.6 ns]; heap 0 B<br>Decode: 51.5 ns [50 ns, 51.6 ns]; heap 0 B | Encode: 25.3 ns [24.5 ns, 25.5 ns]; heap 0 B<br>Decode: 51.4 ns [50.7 ns, 54.3 ns]; heap 0 B | Encode: 24.9 ns [24.4 ns, 25.4 ns]<br>Decode: 53.1 ns [50.9 ns, 54.4 ns] | Encode: 634 ns [586 ns, 658 ns]<br>Decode: 211 ns [211 ns, 217 ns] | Encode: 43.1 ns [42.5 ns, 45.6 ns]<br>Decode: 40.3 ns [39.9 ns, 41.7 ns] |
| 33 B | Encode: 47.7 ns [46.4 ns, 49.7 ns]; heap 0 B<br>Decode: 52.1 ns; heap 0 B | Encode: 51.1 ns [48.4 ns, 52.4 ns]; heap 0 B<br>Decode: 52.7 ns [52.4 ns, 54.6 ns]; heap 0 B | Encode: 65.6 ns [63.5 ns, 66.7 ns]<br>Decode: 53 ns [51.9 ns, 54.1 ns] | Encode: 619 ns [618 ns, 665 ns]<br>Decode: 224 ns [221 ns, 232 ns] | Encode: —<br>Decode: — |
| 52 B | Encode: 108 ns [106 ns, 114 ns]; heap 0 B<br>Decode: 96.2 ns [94.1 ns, 99.3 ns]; heap 0 B | Encode: 111 ns [110 ns, 113 ns]; heap 46.9 KiB<br>Decode: 97 ns [95.5 ns, 98.9 ns]; heap 0 B | Encode: 133 ns [130 ns, 136 ns]<br>Decode: 100 ns | Encode: 1.77 µs [1.75 µs, 1.91 µs]<br>Decode: 532 ns [525 ns, 548 ns] | Encode: —<br>Decode: — |
| 63 B | Encode: 142 ns [138 ns, 146 ns]; heap 0 B<br>Decode: 132 ns [130 ns, 136 ns]; heap 0 B | Encode: 119 ns [118 ns, 123 ns]; heap 46.9 KiB<br>Decode: 134 ns [132 ns, 138 ns]; heap 0 B | Encode: 164 ns [159 ns, 167 ns]<br>Decode: 134 ns [133 ns, 138 ns] | Encode: 2.7 µs [2.66 µs, 2.84 µs]<br>Decode: 793 ns [778 ns, 807 ns] | Encode: —<br>Decode: — |
| 64 B | Encode: 98.3 ns [97.5 ns, 101 ns]; heap 0 B<br>Decode: 134 ns; heap 0 B | Encode: 98.8 ns [96.9 ns, 100 ns]; heap 0 B<br>Decode: 137 ns [134 ns, 139 ns]; heap 0 B | Encode: 98.4 ns<br>Decode: 138 ns [133 ns, 141 ns] | Encode: 2.77 µs [2.72 µs, 2.96 µs]<br>Decode: 799 ns [783 ns, 825 ns] | Encode: 90.1 ns [88.3 ns, 93 ns]<br>Decode: 123 ns |
| 65 B | Encode: 149 ns [148 ns, 156 ns]; heap 0 B<br>Decode: 135 ns [132 ns, 136 ns]; heap 0 B | Encode: 174 ns [172 ns, 178 ns]; heap 46.9 KiB<br>Decode: 138 ns; heap 0 B | Encode: 174 ns [169 ns, 175 ns]<br>Decode: 136 ns [133 ns, 138 ns] | Encode: 2.86 µs [2.86 µs, 3.02 µs]<br>Decode: 849 ns [817 ns, 860 ns] | Encode: —<br>Decode: — |
| 128 B | Encode: 358 ns [354 ns, 368 ns]; heap 0 B<br>Decode: 424 ns [412 ns, 438 ns]; heap 0 B | Encode: 290 ns [289 ns, 300 ns]; heap 46.9 KiB<br>Decode: 434 ns [424 ns, 447 ns]; heap 0 B | Encode: 537 ns [516 ns, 539 ns]<br>Decode: 439 ns [428 ns, 447 ns] | Encode: 12.8 µs [12.6 µs, 13.5 µs]<br>Decode: 3.44 µs [3.37 µs, 3.56 µs] | Encode: —<br>Decode: — |
| 256 B | Encode: 1.17 µs; heap 0 B<br>Decode: 1.54 µs [1.48 µs, 1.72 µs]; heap 0 B | Encode: 840 ns [833 ns, 862 ns]; heap 46.9 KiB<br>Decode: 1.6 µs [1.48 µs, 1.73 µs]; heap 0 B | Encode: 2.01 µs [1.9 µs, 2.02 µs]<br>Decode: 1.59 µs [1.5 µs, 1.64 µs] | Encode: 54.7 µs [54.7 µs, 57.8 µs]<br>Decode: 16.4 µs [15.7 µs, 17.2 µs] | Encode: —<br>Decode: — |
| 512 B | Encode: 3.85 µs [3.79 µs, 4.06 µs]; heap 0 B<br>Decode: 5.54 µs [5.43 µs, 6.05 µs]; heap 0 B | Encode: 2.77 µs [2.73 µs, 2.94 µs]; heap 46.9 KiB<br>Decode: 2.48 µs [2.45 µs, 2.54 µs]; heap 40 KiB | Encode: 7.37 µs [7.27 µs, 8.14 µs]<br>Decode: 5.61 µs [5.42 µs, 5.83 µs] | Encode: 234 µs [228 µs, 254 µs]<br>Decode: 71.5 µs [70.9 µs, 76 µs] | Encode: —<br>Decode: — |
| 1 KiB | Encode: 12.3 µs; heap 0 B<br>Decode: 21.7 µs [20.8 µs, 23.1 µs]; heap 0 B | Encode: 9.84 µs [9.77 µs, 10.1 µs]; heap 181 KiB<br>Decode: 8.7 µs [8.6 µs, 8.9 µs]; heap 154 KiB | Encode: 28.9 µs<br>Decode: 20.9 µs [20.2 µs, 22.3 µs] | Encode: 936 µs [931 µs, 983 µs]<br>Decode: 306 µs [304 µs, 327 µs] | Encode: —<br>Decode: — |
| 1,504 B | Encode: 24.8 µs; heap 0 B<br>Decode: 47.8 µs [44.4 µs, 49.6 µs]; heap 0 B | Encode: 20.6 µs [20.4 µs, 21.1 µs]; heap 712 KiB<br>Decode: 18 µs; heap 602 KiB | Encode: 59.7 µs [58.4 µs, 65.4 µs]<br>Decode: 44 µs [42 µs, 48.4 µs] | Encode: 2.04 ms [2.02 ms, 2.15 ms]<br>Decode: 674 µs [668 µs, 712 µs] | Encode: —<br>Decode: — |
| 1,875 B | Encode: 38.5 µs; heap 0 B<br>Decode: 63.5 µs [61.6 µs, 66.6 µs]; heap 13.1 KiB | Encode: 31.6 µs; heap 712 KiB<br>Decode: 27.2 µs [27 µs, 28 µs]; heap 602 KiB | Encode: 91.3 µs [89.4 µs, 105 µs]<br>Decode: 71.8 µs [67.5 µs, 77.5 µs] | Encode: 3.15 ms [3.14 ms, 3.29 ms]<br>Decode: 1.05 ms [1.05 ms, 1.11 ms] | Encode: —<br>Decode: — |
| 2 KiB | Encode: 42.9 µs [42.7 µs, 44 µs]; heap 0 B<br>Decode: 66.8 µs [65.2 µs, 68.4 µs]; heap 13.4 KiB | Encode: 37 µs [36.7 µs, 37.9 µs]; heap 712 KiB<br>Decode: 31.9 µs; heap 602 KiB | Encode: 110 µs [109 µs, 115 µs]<br>Decode: 80.7 µs [76.4 µs, 88.3 µs] | Encode: 3.77 ms [3.75 ms, 3.93 ms]<br>Decode: 1.25 ms [1.25 ms, 1.31 ms] | Encode: —<br>Decode: — |
| 4 KiB | Encode: 248 µs [246 µs, 254 µs]; heap 43.8 KiB<br>Decode: 178 µs; heap 34.2 KiB | Encode: 144 µs [143 µs, 148 µs]; heap 2.76 MiB<br>Decode: 121 µs; heap 2.32 MiB | Encode: 442 µs [429 µs, 467 µs]<br>Decode: 319 µs [306 µs, 354 µs] | Encode: 15.2 ms [15 ms, 16.1 ms]<br>Decode: 5.06 ms [5.05 ms, 5.27 ms] | Encode: —<br>Decode: — |
| 8 KiB | Encode: 576 µs [575 µs, 592 µs]; heap 86.9 KiB<br>Decode: 429 µs; heap 67.7 KiB | Encode: 570 µs [566 µs, 585 µs]; heap 11 MiB<br>Decode: 427 µs [416 µs, 431 µs]; heap 67.7 KiB | Encode: 1.75 ms [1.74 ms, 1.8 ms]<br>Decode: 1.28 ms [1.26 ms, 1.37 ms] | Encode: 60.3 ms [60.3 ms, 62.7 ms]<br>Decode: 20.4 ms | Encode: —<br>Decode: — |
| 16 KiB | Encode: 1.33 ms [1.31 ms, 1.36 ms]; heap 173 KiB<br>Decode: 1.02 ms; heap 135 KiB | Encode: 1.32 ms; heap 173 KiB<br>Decode: 1.01 ms [994 µs, 1.03 ms]; heap 135 KiB | Encode: 7.13 ms [6.86 ms, 7.33 ms]<br>Decode: 5.12 ms [5.07 ms, 5.67 ms] | Encode: 243 ms<br>Decode: 82.8 ms [81.2 ms, 83.9 ms] | Encode: —<br>Decode: — |
| 24 KiB | Encode: 2 ms; heap 235 KiB<br>Decode: 1.81 ms; heap 229 KiB | Encode: 1.99 ms; heap 235 KiB<br>Decode: 1.79 ms [1.75 ms, 1.83 ms]; heap 229 KiB | Encode: 15.8 ms [15.7 ms, 16.5 ms]<br>Decode: 11.5 ms [11.4 ms, 12.3 ms] | Encode: 555 ms [545 ms, 562 ms]<br>Decode: 186 ms [183 ms, 189 ms] | Encode: —<br>Decode: — |
| 28 KiB | Encode: 2.22 ms [2.19 ms, 2.26 ms]; heap 269 KiB<br>Decode: 2.2 ms [2.17 ms, 2.25 ms]; heap 257 KiB | Encode: 2.22 ms [2.19 ms, 2.27 ms]; heap 269 KiB<br>Decode: 2.18 ms [2.14 ms, 2.31 ms]; heap 257 KiB | Encode: 22 ms [21.5 ms, 23.1 ms]<br>Decode: 15.6 ms [15 ms, 17 ms] | Encode: 754 ms [743 ms, 767 ms]<br>Decode: 251 ms [249 ms, 266 ms] | Encode: —<br>Decode: — |
| 32 KiB | Encode: 3.02 ms [3 ms, 3.14 ms]; heap 346 KiB<br>Decode: 2.37 ms; heap 272 KiB | Encode: 3.02 ms [3.01 ms, 3.15 ms]; heap 346 KiB<br>Decode: 2.36 ms [2.31 ms, 2.45 ms]; heap 272 KiB | Encode: 28.4 ms [27.7 ms, 29.3 ms]<br>Decode: 20.3 ms [20 ms, 21.7 ms] | Encode: 984 ms [969 ms, 1.02 s]<br>Decode: 328 ms [325 ms, 348 ms] | Encode: —<br>Decode: — |
| 36 KiB | Encode: 3.39 ms [3.28 ms, 3.42 ms]; heap 371 KiB<br>Decode: 2.83 ms [2.81 ms, 3.11 ms]; heap 429 KiB | Encode: 3.37 ms [3.3 ms, 3.4 ms]; heap 371 KiB<br>Decode: 2.8 ms [2.75 ms, 2.91 ms]; heap 429 KiB | Encode: 36.2 ms [35.3 ms, 37.5 ms]<br>Decode: 26 ms [25.8 ms, 27.6 ms] | Encode: 1.25 s [1.23 s, 1.3 s]<br>Decode: 420 ms [414 ms, 443 ms] | Encode: —<br>Decode: — |
| 48 KiB | Encode: 4.56 ms [4.52 ms, 4.78 ms]; heap 472 KiB<br>Decode: 4.16 ms [4.07 ms, 4.28 ms]; heap 467 KiB | Encode: 4.54 ms [4.51 ms, 4.69 ms]; heap 472 KiB<br>Decode: 4.08 ms [4.05 ms, 4.32 ms]; heap 467 KiB | Encode: 66.5 ms [63.2 ms, 67.9 ms]<br>Decode: 45.6 ms [43.5 ms, 50.3 ms] | Encode: 2.19 s [2.18 s, 2.33 s]<br>Decode: 735 ms [735 ms, 810 ms] | Encode: —<br>Decode: — |
| 64 KiB | Encode: 6.84 ms [6.81 ms, 7.45 ms]; heap 691 KiB<br>Decode: 5.43 ms [5.36 ms, 5.67 ms]; heap 549 KiB | Encode: 6.84 ms [6.8 ms, 7.27 ms]; heap 691 KiB<br>Decode: 5.42 ms [5.36 ms, 5.99 ms]; heap 549 KiB | Encode: 115 ms [111 ms, 118 ms]<br>Decode: 81.1 ms [76.2 ms, 88.7 ms] | Encode: 3.88 s [3.88 s, 4.24 s]<br>Decode: 1.31 s [1.3 s, 1.42 s] | Encode: —<br>Decode: — |
| 128 KiB | Encode: 15.5 ms; heap 1.16 MiB<br>Decode: 12.3 ms [12.3 ms, 12.7 ms]; heap 1.08 MiB | Encode: 15.5 ms [15.3 ms, 15.8 ms]; heap 1.16 MiB<br>Decode: 12.3 ms [12.2 ms, 12.6 ms]; heap 1.08 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 144 KiB | Encode: 17 ms [16.8 ms, 17.4 ms]; heap 1.26 MiB<br>Decode: 14.8 ms [14.6 ms, 15.6 ms]; heap 1.52 MiB | Encode: 17 ms [16.8 ms, 17.3 ms]; heap 1.26 MiB<br>Decode: 14.6 ms [14.5 ms, 15.1 ms]; heap 1.52 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 256 KiB | Encode: 34.8 ms [34.7 ms, 35.8 ms]; heap 2.13 MiB<br>Decode: 28 ms [27.9 ms, 29 ms]; heap 1.97 MiB | Encode: 34.8 ms [34.5 ms, 36 ms]; heap 2.13 MiB<br>Decode: 27.8 ms [27.5 ms, 29 ms]; heap 1.97 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 512 KiB | Encode: 77.7 ms [77.3 ms, 81.1 ms]; heap 4.08 MiB<br>Decode: 62.8 ms [62.5 ms, 65 ms]; heap 3.76 MiB | Encode: 77.5 ms [77.2 ms, 81 ms]; heap 4.08 MiB<br>Decode: 63 ms [62.4 ms, 65 ms]; heap 3.76 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 1 MiB | Encode: 173 ms [172 ms, 178 ms]; heap 7.97 MiB<br>Decode: 141 ms [140 ms, 146 ms]; heap 7.33 MiB | Encode: 172 ms [172 ms, 179 ms]; heap 7.97 MiB<br>Decode: 140 ms [140 ms, 145 ms]; heap 7.33 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 2 MiB | Encode: 381 ms [379 ms, 393 ms]; heap 15.7 MiB<br>Decode: 313 ms [312 ms, 322 ms]; heap 14.5 MiB | Encode: 380 ms [380 ms, 392 ms]; heap 15.7 MiB<br>Decode: 312 ms; heap 14.5 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 4 MiB | Encode: 841 ms; heap 31.3 MiB<br>Decode: 693 ms [692 ms, 713 ms]; heap 28.8 MiB | Encode: 841 ms [834 ms, 860 ms]; heap 31.3 MiB<br>Decode: 706 ms [693 ms, 729 ms]; heap 28.8 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |

</details>

## Measurement limits

Warm native measurements reuse 64-byte-aligned input and caller-output buffers.
The timer surrounds repeated public calls inside the cdylib, crossing Python/FFI
once per batch. Warm decode uses prevalidated UTF-8; Base58 digit validation stays
inside the public decoder. Loading, fixture construction and caller-buffer setup
are outside timing. Invalid inputs, zero-prefixed workloads and owned outputs
need their own measurements.

First-call costs require separate fresh processes. Time the single-call export
before any conversion initializes its tables, and include codec setup and internal
allocation. Record whether UTF-8 checking is inside that timer. Construct and
independently verify the expected bytes outside timing; poison output before each
call and check the returned length and bytes afterwards. Single-call CPU clocks
can have coarse resolution, so retain process/copy ranges. Warm medians do not predict first-call latency.

For small source changes, use a paired run with byte-identical controls and fresh
library copies. Retain observed variation and report incomplete loader/call-order
balancing. Code alignment, dynamic mapping, file-page placement and background
load can move small cells. A shifted identical control prevents attributing the
whole observed change to source. Keep repeats separate from the primary cohort;
do not discard observations or silently normalize them by a control ratio.

Inspect default/cache and fat/off LTO independently. Compare reached hot loops as
well as symbol lists with `scripts/check_simd_inlining.py --compare OLD NEW`.
Iterator forms can remove bounds checks while retaining constructor calls or
changing vectorization, spills and stack frames. Check copies, reloads, helper
calls and loop layout in the linked consumer. Assembly establishes emitted work;
latency claims still require measurement. The decoder's validation invariant and
its test coverage remain documented in [DESIGN.md](../DESIGN.md) and
[CORRECTNESS.md](../CORRECTNESS.md).

## First-call decode

Separate native measurements use **16 fresh processes × 2 file copies** for each
LTO/policy/input size. Input is `"2"` repeated 1,408, 2,816, 5,632 or 32,768 Base58
characters. An independent Python bigint oracle checks exact length and bytes;
output is poisoned before timing. Loading, oracle construction and caller buffers
are outside timing. Codec initialization, internal allocation and the single-call
export's UTF-8 check remain inside. Calls rotate over both copy positions.
GCP pins CPU 1 under the shared VM lock. The median is over copies of each copy's
process median; brackets give the full observed process/copy range. Short calls
have coarse CPU-clock resolution.

| Host / LTO / policy | Input characters | First decode [range] |
| --- | ---: | ---: |
| m5 / fat / default | 1,408 | 8.25 µs [5 µs, 72 µs] |
| m5 / fat / default | 2,816 | 12.5 µs [10 µs, 16 µs] |
| m5 / fat / default | 5,632 | 31 µs [28 µs, 44 µs] |
| m5 / fat / default | 32,768 | 302 µs [288 µs, 364 µs] |
| m5 / fat / cache | 1,408 | 56.8 µs [53 µs, 389 µs] |
| m5 / fat / cache | 2,816 | 192 µs [180 µs, 279 µs] |
| m5 / fat / cache | 5,632 | 742 µs [713 µs, 881 µs] |
| m5 / fat / cache | 32,768 | 480 µs [454 µs, 761 µs] |
| m5 / off / default | 1,408 | 11.2 µs [9 µs, 178 µs] |
| m5 / off / default | 2,816 | 17 µs [14 µs, 24 µs] |
| m5 / off / default | 5,632 | 36.2 µs [34 µs, 40 µs] |
| m5 / off / default | 32,768 | 322 µs [310 µs, 373 µs] |
| m5 / off / cache | 1,408 | 68 µs [60 µs, 333 µs] |
| m5 / off / cache | 2,816 | 208 µs [197 µs, 246 µs] |
| m5 / off / cache | 5,632 | 832 µs [802 µs, 879 µs] |
| m5 / off / cache | 32,768 | 500 µs [477 µs, 555 µs] |
| gcp / fat / default | 1,408 | 15.2 µs [13.2 µs, 20.3 µs] |
| gcp / fat / default | 2,816 | 21.5 µs [18.5 µs, 32.9 µs] |
| gcp / fat / default | 5,632 | 35.5 µs [31.5 µs, 41.8 µs] |
| gcp / fat / default | 32,768 | 305 µs [294 µs, 330 µs] |
| gcp / fat / cache | 1,408 | 88.5 µs [86.7 µs, 93.6 µs] |
| gcp / fat / cache | 2,816 | 298 µs [294 µs, 322 µs] |
| gcp / fat / cache | 5,632 | 43.6 µs [38 µs, 80.6 µs] |
| gcp / fat / cache | 32,768 | 308 µs [301 µs, 331 µs] |
| gcp / off / default | 1,408 | 20.2 µs [18.9 µs, 29.2 µs] |
| gcp / off / default | 2,816 | 30.2 µs [27 µs, 43.1 µs] |
| gcp / off / default | 5,632 | 45.7 µs [42.2 µs, 56.3 µs] |
| gcp / off / default | 32,768 | 346 µs [334 µs, 381 µs] |
| gcp / off / cache | 1,408 | 95.7 µs [92.9 µs, 101 µs] |
| gcp / off / cache | 2,816 | 303 µs [299 µs, 317 µs] |
| gcp / off / cache | 5,632 | 54.3 µs [48.9 µs, 84.2 µs] |
| gcp / off / cache | 32,768 | 346 µs [339 µs, 364 µs] |

## Linked size and compact

The same timing artifacts supply these section and stripped-file byte counts,
after subtracting each configuration's matching empty consumer. Both conversion
directions are reachable. Unstripped consumers are timed; size accounting uses
their stripped copies. Code, readonly, initialized data and BSS are different
categories; stripped-file size includes layout and metadata. Mach-O and ELF
categories are not directly interchangeable. Signed BSS can be negative after
scaffold subtraction; it does not measure retained heap. `.rlib` size does not
measure deployment size.

The encoding `CHAR_PAIRS` constant contains 3,364 two-byte entries (6,728 B),
included in readonly data when its path is reachable.

| Host / LTO / consumer | Code B | Readonly B | Initialized data B | BSS B | Stripped file B |
| --- | ---: | ---: | ---: | ---: | ---: |
| m5 / fat / Auto | 98,928 | 27,685 | 16 | 0 | 115,840 |
| m5 / fat / No allocation | 10,352 | 10,440 | 16 | 0 | 16,624 |
| m5 / fat / bs58 | 1,408 | 934 | 0 | 0 | 0 |
| m5 / fat / five8 | 11,904 | 2,014 | 0 | 0 | 16,528 |
| m5 / fat / Auto + cache | 101,256 | 28,482 | 1,736 | 0 | 115,856 |
| m5 / off / Auto | 111,064 | 56,287 | 8 | 0 | 165,456 |
| m5 / off / No allocation | 11,480 | 12,376 | 8 | 0 | 33,120 |
| m5 / off / bs58 | 1,600 | 990 | 0 | 0 | 0 |
| m5 / off / five8 | 11,904 | 2,050 | 0 | 0 | 16,528 |
| m5 / off / Auto + cache | 112,792 | 57,919 | 1,728 | 0 | 165,504 |
| gcp / fat / Auto | 494,045 | 46,628 | 8,480 | -328 | 549,200 |
| gcp / fat / No allocation | 21,824 | 14,308 | 520 | 160 | 36,712 |
| gcp / fat / bs58 | 2,096 | 924 | 144 | -3,184 | 3,184 |
| gcp / fat / five8 | 12,080 | 1,768 | 48 | -1,616 | 13,904 |
| gcp / fat / Auto + cache | 495,437 | 46,472 | 10,384 | -1,722 | 552,320 |
| gcp / off / Auto | 555,251 | 78,420 | 11,104 | -1,744 | 644,816 |
| gcp / off / No allocation | 22,368 | 23,188 | 824 | -1,336 | 46,392 |
| gcp / off / bs58 | 2,256 | 1,012 | 152 | 664 | 3,432 |
| gcp / off / five8 | 12,288 | 1,792 | 48 | -1,840 | 14,128 |
| gcp / off / Auto + cache | 556,275 | 86,356 | 12,944 | 1,490 | 655,616 |

Wasm CODE and DATA are section payloads above the matching empty module. Initial
linear memory is the module’s absolute declared minimum, including its scaffold;
it is not a warm high-water mark or a retained-heap measurement.

| Wasm ISA / consumer / fat LTO | CODE B | DATA B | Stripped file B | Initial linear memory B |
| --- | ---: | ---: | ---: | ---: |
| Scalar / Auto | 129,019 | 17,157 | 146,465 | 1,114,112 |
| Scalar / No allocation | 14,592 | 9,680 | 24,298 | 1,114,112 |
| Scalar / bs58 | 2,814 | 760 | 3,590 | 1,114,112 |
| Scalar / five8 | 10,242 | 1,656 | 11,913 | 1,114,112 |
| Scalar / Auto + cache | 132,451 | 16,645 | 149,363 | 1,114,112 |
| SIMD128 / Auto | 157,756 | 18,181 | 176,228 | 1,114,112 |
| SIMD128 / No allocation | 16,272 | 9,728 | 26,027 | 1,114,112 |
| SIMD128 / bs58 | 2,881 | 760 | 3,657 | 1,114,112 |
| SIMD128 / five8 | 12,174 | 504 | 12,693 | 1,114,112 |
| SIMD128 / Auto + cache | 161,784 | 17,713 | 179,766 | 1,114,112 |

`compact` selects eight instead of twelve x86 IFMA widths, trading linked code
for more chunks on some multiplication shapes. These measurements use the default
twelve-width policy.

## Wasm SIMD128

Separate fat-LTO builds enable `-C target-feature=+simd128` for the library and
all comparator probes. These require a SIMD-capable engine. The source, M5 host,
compiler, Node/V8 runtime, fixtures, clock and five-process/three-batch sampling
match the scalar protocol; measurements run in a separate cohort.

Each cell labels absolute **Encode** and **Decode** medians. These rows are independent
of the scalar README figure; linked sizes are listed by ISA above. Brackets show
observed process ranges when the spread exceeds 3%.
Auto cells give peak internal heap beside each direction under the same
convention as the scalar tables.

| Payload | Auto | Auto + cache | No allocation | bs58 | five8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 32 B | Encode: 25.2 ns; heap 0 B<br>Decode: 45.6 ns; heap 0 B | Encode: 24.9 ns; heap 0 B<br>Decode: 47.5 ns; heap 0 B | Encode: 25.4 ns [24.7 ns, 25.6 ns]<br>Decode: 46.4 ns | Encode: 596 ns [591 ns, 610 ns]<br>Decode: 208 ns | Encode: 44.7 ns [44.1 ns, 45.5 ns]<br>Decode: 39.9 ns |
| 64 B | Encode: 59.9 ns; heap 0 B<br>Decode: 126 ns; heap 0 B | Encode: 59.7 ns; heap 0 B<br>Decode: 131 ns [128 ns, 133 ns]; heap 0 B | Encode: 60.4 ns [59.1 ns, 63.4 ns]<br>Decode: 130 ns [123 ns, 133 ns] | Encode: 2.75 µs<br>Decode: 787 ns | Encode: 91.5 ns [90 ns, 94.8 ns]<br>Decode: 104 ns |
| 512 B | Encode: 3.98 µs; heap 0 B<br>Decode: 5.97 µs [5.42 µs, 6.09 µs]; heap 0 B | Encode: 1.13 µs [1.11 µs, 1.15 µs]; heap 46.9 KiB<br>Decode: 943 ns; heap 40 KiB | Encode: 7.45 µs [7.39 µs, 7.88 µs]<br>Decode: 5.48 µs [5.23 µs, 5.89 µs] | Encode: 230 µs<br>Decode: 72.9 µs | Encode: —<br>Decode: — |
| 4 KiB | Encode: 106 µs; heap 43.8 KiB<br>Decode: 119 µs [118 µs, 127 µs]; heap 34.2 KiB | Encode: 50.4 µs; heap 2.76 MiB<br>Decode: 40.4 µs [40 µs, 41.5 µs]; heap 2.32 MiB | Encode: 453 µs [435 µs, 489 µs]<br>Decode: 324 µs [305 µs, 328 µs] | Encode: 15.3 ms [15.2 ms, 15.7 ms]<br>Decode: 5.16 ms | Encode: —<br>Decode: — |
| 64 KiB | Encode: 2.76 ms; heap 691 KiB<br>Decode: 2.81 ms [2.75 ms, 3.07 ms]; heap 549 KiB | Encode: 2.72 ms; heap 691 KiB<br>Decode: 2.82 ms [2.73 ms, 2.9 ms]; heap 549 KiB | Encode: 115 ms [114 ms, 122 ms]<br>Decode: 83.2 ms [82.7 ms, 93.1 ms] | Encode: 3.96 s<br>Decode: 1.34 s [1.31 s, 1.42 s] | Encode: —<br>Decode: — |
| 1 MiB | Encode: 65.3 ms [65 ms, 71.1 ms]; heap 7.97 MiB<br>Decode: 63.8 ms [63.3 ms, 70.2 ms]; heap 7.33 MiB | Encode: 67 ms [66.7 ms, 72 ms]; heap 7.97 MiB<br>Decode: 63.6 ms [63.2 ms, 68.7 ms]; heap 7.33 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |
| 4 MiB | Encode: 310 ms; heap 31.3 MiB<br>Decode: 299 ms; heap 28.8 MiB | Encode: 311 ms; heap 31.3 MiB<br>Decode: 300 ms; heap 28.8 MiB | Encode: —<br>Decode: — | Encode: —<br>Decode: — | Encode: —<br>Decode: — |

## Cache and memory

`cache` changes dispatch and leaf policy as well as retention. First calls can
build tables. Code-derived capacities and ownership are in
[DESIGN.md](../DESIGN.md#heap-stack-and-cache-costs). Per-call scratch, owned tables,
allocator overhead and concurrent calls add to retention. Retained capacity is
not an active-heap bound. Wasm linear-memory pages need not return to the host.

Heap measurements dated **2026-12-02** use source
[`1936f6b13b8b`](https://github.com/elichai/faster-base58/commit/1936f6b13b8bd2d7d25aca5a32f1e02ce4d374d5).
The M5, GCP and scalar/SIMD128 Wasm hosts and compilers match the platform
descriptions above: Rust 1.99.1 on M5/Wasm, Rust 1.99.0 on GCP and Node 26.14.0 /
V8 14.6.202.34 for Wasm. Builds use generic CPU flags, opt-level 3, fat LTO and
16 codegen units. Default, `cache` and no-default-feature consumers are separate
builds. None enables `__internals`, `check` or `compact`.

`scripts/resource_report.py public-heap` runs counted `code_size.py` public consumers. Each
operation, feature policy and size starts a fresh native process or Wasm instance.
One first call and one warm call are counted, with three fresh-process repeats.
The independent integer oracle constructs a significant integer of exactly the
reported byte length as `(58**digits - 1) // 57`; its Bitcoin Base58 encoding is
`digits` copies of `2`. These fixtures contain no leading zeros and differ from
the timing fixtures. Exact output, unchanged inputs, output tails and buffer guards
are checked outside each counting window. Empty consumers and no-allocation
consumers provide zero-allocation controls through 64 KiB.

**Only library-internal heap appears in the tables.** Caller input, output and
guard buffers are allocated before counting and subtracted from live storage.
Owned result storage is excluded; `.into_string()` / `.into_vec()` need their
output capacity in addition to these borrowed-conversion costs. The warm peak
includes both per-call workspace and tables retained by this case's first call.
It is not just newly allocated bytes. Encode and decode run in independent
processes; their retained tables are not combined. A mixed workload can retain
more classes, up to the code-derived cache capacities in DESIGN.md.

Requests count allocations plus reallocations. Peaks track live Rust requested
layouts, with the net live-size change on reallocation. They exclude stack,
allocator overhead, temporary storage inside the allocator, Wasm linear-memory
page slack and RSS. Input values, leading zeros, CPU dispatch and call history can
change heap use; these measurements are not upper bounds. No-allocation controls
make zero requests. All three repeats agree exactly for every published cell.

The tables below separate first-call peak, retained storage and request counts.
Each cell labels encode and decode; cached request cells also label cold and warm calls.
Default first-call and warm peaks and request counts match for these fixtures.

<details>
<summary>Apple M5 Pro: first calls and retained heap</summary>

| Payload | Default requests | Cached first-call peak | Cached retained heap | Cached requests |
| --- | ---: | ---: | ---: | ---: |
| 0 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 32 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 64 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 512 B | Encode: 0<br>Decode: 0 | Encode: 52.6 KiB<br>Decode: 44.3 KiB | Encode: 47 KiB<br>Decode: 40.2 KiB | Cold: encode 3, decode 3<br>Warm: encode 0, decode 0 |
| 4 KiB | Encode: 0<br>Decode: 0 | Encode: 2.8 MiB<br>Decode: 2.36 MiB | Encode: 2.76 MiB<br>Decode: 2.32 MiB | Cold: encode 3, decode 3<br>Warm: encode 0, decode 0 |
| 64 KiB | Encode: 6<br>Decode: 5 | Encode: 691 KiB<br>Decode: 711 KiB | Encode: 192 KiB<br>Decode: 250 KiB | Cold: encode 6, decode 8<br>Warm: encode 3, decode 2 |
| 1 MiB | Encode: 6<br>Decode: 5 | Encode: 7.97 MiB<br>Decode: 7.49 MiB | Encode: 0 B<br>Decode: 346 KiB | Cold: encode 6, decode 8<br>Warm: encode 6, decode 2 |
| 4 MiB | Encode: 6<br>Decode: 5 | Encode: 31.3 MiB<br>Decode: 29.4 MiB | Encode: 0 B<br>Decode: 602 KiB | Cold: encode 6, decode 8<br>Warm: encode 6, decode 5 |

</details>

<details>
<summary>AMD EPYC 9B45 (generic x86-64): first calls and retained heap</summary>

| Payload | Default requests | Cached first-call peak | Cached retained heap | Cached requests |
| --- | ---: | ---: | ---: | ---: |
| 0 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 32 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 64 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 512 B | Encode: 0<br>Decode: 0 | Encode: 52.6 KiB<br>Decode: 0 B | Encode: 47 KiB<br>Decode: 0 B | Cold: encode 3, decode 0<br>Warm: encode 0, decode 0 |
| 4 KiB | Encode: 0<br>Decode: 1 | Encode: 79.3 KiB<br>Decode: 26.3 KiB | Encode: 47 KiB<br>Decode: 0 B | Cold: encode 8, decode 1<br>Warm: encode 5, decode 1 |
| 64 KiB | Encode: 6<br>Decode: 5 | Encode: 691 KiB<br>Decode: 536 KiB | Encode: 192 KiB<br>Decode: 96 KiB | Cold: encode 6, decode 5<br>Warm: encode 3, decode 2 |
| 1 MiB | Encode: 6<br>Decode: 5 | Encode: 7.97 MiB<br>Decode: 7.29 MiB | Encode: 0 B<br>Decode: 192 KiB | Cold: encode 6, decode 5<br>Warm: encode 6, decode 2 |
| 4 MiB | Encode: 6<br>Decode: 5 | Encode: 31.3 MiB<br>Decode: 28.7 MiB | Encode: 0 B<br>Decode: 0 B | Cold: encode 6, decode 5<br>Warm: encode 6, decode 5 |

</details>

<details>
<summary>Scalar Wasm on M5: first calls and retained heap</summary>

| Payload | Default requests | Cached first-call peak | Cached retained heap | Cached requests |
| --- | ---: | ---: | ---: | ---: |
| 0 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 32 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 64 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 512 B | Encode: 0<br>Decode: 0 | Encode: 52.5 KiB<br>Decode: 44.2 KiB | Encode: 46.9 KiB<br>Decode: 40 KiB | Cold: encode 3, decode 3<br>Warm: encode 0, decode 0 |
| 4 KiB | Encode: 6<br>Decode: 5 | Encode: 2.8 MiB<br>Decode: 2.36 MiB | Encode: 2.76 MiB<br>Decode: 2.32 MiB | Cold: encode 3, decode 3<br>Warm: encode 0, decode 0 |
| 64 KiB | Encode: 6<br>Decode: 5 | Encode: 691 KiB<br>Decode: 549 KiB | Encode: 192 KiB<br>Decode: 96 KiB | Cold: encode 6, decode 5<br>Warm: encode 3, decode 2 |
| 1 MiB | Encode: 6<br>Decode: 5 | Encode: 7.97 MiB<br>Decode: 7.33 MiB | Encode: 0 B<br>Decode: 192 KiB | Cold: encode 6, decode 5<br>Warm: encode 6, decode 2 |
| 4 MiB | Encode: 6<br>Decode: 5 | Encode: 31.3 MiB<br>Decode: 28.8 MiB | Encode: 0 B<br>Decode: 0 B | Cold: encode 6, decode 5<br>Warm: encode 6, decode 5 |

</details>

<details>
<summary>SIMD128 Wasm on M5: first calls and retained heap</summary>

| Payload | Default requests | Cached first-call peak | Cached retained heap | Cached requests |
| --- | ---: | ---: | ---: | ---: |
| 0 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 32 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 64 B | Encode: 0<br>Decode: 0 | Encode: 0 B<br>Decode: 0 B | Encode: 0 B<br>Decode: 0 B | Cold: encode 0, decode 0<br>Warm: encode 0, decode 0 |
| 512 B | Encode: 0<br>Decode: 0 | Encode: 52.5 KiB<br>Decode: 44.2 KiB | Encode: 46.9 KiB<br>Decode: 40 KiB | Cold: encode 3, decode 3<br>Warm: encode 0, decode 0 |
| 4 KiB | Encode: 6<br>Decode: 5 | Encode: 2.8 MiB<br>Decode: 2.36 MiB | Encode: 2.76 MiB<br>Decode: 2.32 MiB | Cold: encode 3, decode 3<br>Warm: encode 0, decode 0 |
| 64 KiB | Encode: 6<br>Decode: 5 | Encode: 691 KiB<br>Decode: 549 KiB | Encode: 192 KiB<br>Decode: 96 KiB | Cold: encode 6, decode 5<br>Warm: encode 3, decode 2 |
| 1 MiB | Encode: 6<br>Decode: 5 | Encode: 7.97 MiB<br>Decode: 7.33 MiB | Encode: 0 B<br>Decode: 192 KiB | Cold: encode 6, decode 5<br>Warm: encode 6, decode 2 |
| 4 MiB | Encode: 6<br>Decode: 5 | Encode: 31.3 MiB<br>Decode: 28.8 MiB | Encode: 0 B<br>Decode: 0 B | Cold: encode 6, decode 5<br>Warm: encode 6, decode 5 |

</details>

For internal backend studies, `scripts/resource_report.py build --count-allocations`
and `run` remain available. Those workers enable `__internals` and are separate
from the public-consumer cohort here.

## Measure and update

Use an idle host, AC power on laptops, and ignored `target/measurements/` output.
Build all artifacts before timing. On the shared VM, use `/mnt/bench`, wait for its
shared lock and pin the timing worker. Do not overlap our timing with builds/tests.
Record source, target, compiler, CPU flags, features, effective LTO, clock, fixture,
buffer ownership/alignment, warm/cold scope and sampling with every published run.

For example, build an ordinary public consumer, selecting the host's target:

```sh
CARGO_PROFILE_RELEASE_LTO=fat python3 -B scripts/code_size.py --source . --output target/measurements/native-default --target aarch64-apple-darwin --cpu generic --backends empty,auto,no-alloc,bs58,five8 --directions both --kinds cdylib
CARGO_PROFILE_RELEASE_LTO=fat python3 -B scripts/code_size.py --source . --output target/measurements/native-cache --target aarch64-apple-darwin --cpu generic --backends empty,auto --directions both --kinds cdylib --cache
```

On Linux use `x86_64-unknown-linux-gnu` and `--strip-tool strip`. Time with
`scripts/public_bench.py`, passing `LABEL=PATH`, `--platform`, `--source-commit`
and a new `--output` CSV. `auto` and `auto+cache` identify the two policies; on
Linux add `--cpu N`. Choose copies/processes/batches explicitly and retain their
ranges. Comparator results need matched fixtures, output ownership, build settings
and sampling; missing competitors must not acquire legend entries or estimates.

The generic renderer consumes public timing CSVs and matching size CSVs, and writes
only to a new directory. Normalized CSVs can carry `lto` and `wasm_isa` fields;
the renderer requires consistent values within each platform and includes them
in figure captions. It uses only the Python standard library:

```sh
python3 -B assets/graphs/render_current.py --data TIMINGS.csv --sizes m5=DEFAULT_SIZES.csv m5+cache=CACHE_SIZES.csv --output NEW_FIGURES
python3 -B assets/graphs/render.py --check
python3 -B -m unittest discover -s assets/graphs -p test_render.py
```

Generated CSV/JSON, logs, artifacts and one-off analysis stay outside commits.
Selected tables, SVGs and reusable rendering tools belong in the repository.
The link/SVG check does not verify numeric values or reproduce pixels. Check
published numbers against raw inputs and inspect rendered titles, axes, legends
and captions. README figures and this guide present standalone results; branch
comparisons and merge decisions belong in PR discussions.

## Other measurement scopes

Scalar and SIMD128 Wasm are measured separately. Public heap counts have their
own [untimed cohort](#cache-and-memory). Internal backends, dispatch thresholds,
Base58Check and compact configurations require separate, source-bound cohorts.
Those scopes are outside these timing cohorts.
Wasm timing uses Node/V8 elapsed time, not native process CPU time. Build with
`--target wasm32-unknown-unknown`, optionally `--wasm-simd128`, and use
`scripts/public_bench.py --wasm`. Allocation-counting modules are excluded from
ordinary timing. Criterion uses wall time; some comparator adapters own their
results while Auto reuses caller buffers, so report that distinction.

## Fixed-work arithmetic microbenchmarks

Run `cargo bench --locked --features __internals --bench ct_ntt_tune`.
Every function with a public `ct: bool` policy needs a paired benchmark of
both arms at the same width on the same input. Keep the mapping current
when adding or removing a policy.

| Row | Measured functions | Input |
| --- | --- | --- |
| wrapped CRT carry | `carry_wrapped` | post-Garner residues of a wrapped product |
| wrapped NTT, with and without folding | `wrapped_policy` | full limbs, one or two blocks |
| radix carry | `radix_carry_bench_impl` and `carry_policy` | bounded coefficient pairs, no transform |
| radix finish | `ntt_finish_policy` including fused `carry_policy` | inverse-transform output before Garner |
| radix NTT | `RadixCarryBench::run_policy` | full product of two half-width inputs |

The isolated rows check both outputs against the corresponding product
before timing. Wrapped carry reads the aligned scratch left by the product.
Radix finish overwrites its input, so each batch starts from fresh copies
of the same three planes. Copying, allocation and transform setup are
outside the timer. The working set and timer overhead differ across rows.

Compare within a row. The harness rotates fast, fixed-work and fast control
over nine rounds, reporting median nanoseconds, median paired ratio, its
observed range and the fast/fast ratio. Repeat across fresh processes.
Check ordinary consumers and linked sections with and without LTO before
removing a fast path. Similar timings alone cannot establish constant time.
