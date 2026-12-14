# Changelog

## [Unreleased]

## [0.2.2](https://github.com/elichai/faster-base58/compare/v0.2.1...v0.2.2) - 2026-12-14

### Other

- Remove unreachable radix multiplication fallbacks ([#143](https://github.com/elichai/faster-base58/pull/143))
- Bump sha2 from 0.11.2 to 0.11.3 ([#136](https://github.com/elichai/faster-base58/pull/136))
- Replace log-log public latency figures with linear 0-128 KiB graphs ([#132](https://github.com/elichai/faster-base58/pull/132))
- Remove upward matrix fallbacks and rewrite fuzz targets per OSS-Fuzz guidelines ([#130](https://github.com/elichai/faster-base58/pull/130))

## [0.2.1](https://github.com/elichai/faster-base58/compare/v0.2.0...v0.2.1) - 2026-12-02

### Other

- Refresh public benchmark figures, timings, sizes, and heap docs ([#129](https://github.com/elichai/faster-base58/pull/129))
- add inline attributes to hot dispatch wrappers and small helpers ([#128](https://github.com/elichai/faster-base58/pull/128))
- Add multi-piece polynomial CRT Plan and base 58^5 to radix encoder ([#116](https://github.com/elichai/faster-base58/pull/116))
- Reduce encoder/decoder heap usage and add AVX2 radix Garner dispatch ([#113](https://github.com/elichai/faster-base58/pull/113))
- parallelize coverage, big-endian, and Miri jobs without reducing checks ([#125](https://github.com/elichai/faster-base58/pull/125))
- Remove dead factored chunk-twiddle branches and test MAX_LOG boundary
- Carve NTT pieces sums buffers only when operands exceed SUMS_BLOCKS ([#119](https://github.com/elichai/faster-base58/pull/119))
- Factor CT/GS NTT twiddle tables with L1 chunk materialization
- Switch NTT to Cooley-Tukey / Gentleman-Sande with half-length twiddles and L1 blocking

## [0.2.0](https://github.com/elichai/faster-base58/compare/v0.1.0...v0.2.0) - 2026-11-30

### Other

- Refresh public heap measurements after prepared NTT scratch bounding ([#101](https://github.com/elichai/faster-base58/pull/101))
- Merge Encoder and Decoder into a single Base58 configuration type ([#94](https://github.com/elichai/faster-base58/pull/94))
- Run x86 AVX-512 Miri suites on stock nightly and narrow custom Miri to ARM ([#100](https://github.com/elichai/faster-base58/pull/100))
- Experiment with radix encoding on AVX2 ([#69](https://github.com/elichai/faster-base58/pull/69))
- Bound NTT scratch by prepared transform size ([#68](https://github.com/elichai/faster-base58/pull/68))
- Fuzz AVX2 and SSE4.1 dispatch with build-time ISA ceilings ([#89](https://github.com/elichai/faster-base58/pull/89))
- Bump sha2 from 0.11.1 to 0.11.2 ([#98](https://github.com/elichai/faster-base58/pull/98))
- Bump rand_xoshiro from 0.8.1 to 0.8.2 ([#92](https://github.com/elichai/faster-base58/pull/92))
- Review fixes: 32-bit overflow/alignment, dead-code stripping, hot-path/memory and cleanup improvements ([#93](https://github.com/elichai/faster-base58/pull/93))
- Document internal heap usage by payload size ([#87](https://github.com/elichai/faster-base58/pull/87))
- Restore and refresh public benchmark results near the top of the README ([#86](https://github.com/elichai/faster-base58/pull/86))
- Fix portability lint and clean up README examples ([#85](https://github.com/elichai/faster-base58/pull/85))

## [0.1.0](https://github.com/elichai/faster-base58/releases/tag/v0.1.0) - 2026-11-12

Initial release:

- Bitcoin Base58 encoding and decoding with reusable `Encoder` and `Decoder`
  configurations, caller-provided buffers, exact arrays and owned results.
- Optional Base58Check with checksum verification and one-byte version prefixes.
- `no_std` support. Disable the default `alloc` feature for heap-free conversion.
- Automatic algorithm and CPU selection, including NEON, AVX2, AVX-512 and Wasm
  SIMD128 kernels on supported targets.
- Optional table caching and smaller x86 IFMA kernels through `cache` and `compact`.

See [README.md](README.md) for usage and [CORRECTNESS.md](CORRECTNESS.md) for
verification scope and remaining gaps.
