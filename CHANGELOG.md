# Changelog

## [Unreleased]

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
