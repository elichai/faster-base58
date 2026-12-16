# faster-base58

Bitcoin Base58 encoding and decoding in Rust, with automatic algorithm and CPU
selection. The crate is `no_std` by default. Disable the default `alloc` feature
for heap-free conversion.

```toml
[dependencies]
faster-base58 = "0.2"
```

Requires Rust 1.95 or newer.

## Performance

Timings and internal heap counts measured **2026-12-02**, source
[`1936f6b13b8b`](https://github.com/elichai/faster-base58/commit/1936f6b13b8bd2d7d25aca5a32f1e02ce4d374d5).
Warm public-API **encode / decode** times with reused caller output, generic CPU
flags, release opt-level 3, 16 codegen units and fat LTO. Internal workspace
allocation is timed.
`Auto` uses default features, `Auto + cache` enables caching, and `No allocation`
disables default features. Comparators are bs58 0.5.1 and five8 1.0.0.
Each process interleaves all libraries in three batches calibrated to at least 10 ms.
Bold marks the lowest observed median without a significance claim. No-allocation
and bs58 cover through 64 KiB; five8 covers 32/64 B.
[Methods, ranges, both LTO settings, first calls and resource costs](docs/performance.md).

Each cell labels **Encode** and **Decode**. In the Auto columns, each direction
also shows **peak internal heap** for a warm call, including retained cache tables.
**Input and output storage are excluded.** Heap counts use three fresh-process
repeats and a separate fixture at each payload size; they are requested Rust
layout bytes, not RSS. The no-allocation build uses zero internal heap.
[Heap measurement scope and first-call costs](docs/performance.md#cache-and-memory).

### Apple M5 Pro

Rust 1.99.1 / LLVM 23.1.1, AArch64; process CPU time, 5 processes × 3 file copies.

| Payload | Auto | Auto + cache | No allocation | bs58 | five8 |
|---|---:|---:|---:|---:|---:|
| 32 B | Encode: 11.9 ns; heap 0 B<br>Decode: 13.5 ns; heap 0 B | Encode: **11.8 ns**; heap 0 B<br>Decode: **13.4 ns**; heap 0 B | Encode: 11.8 ns<br>Decode: 13.5 ns | Encode: 797 ns<br>Decode: 328 ns | Encode: 31.4 ns<br>Decode: 32.2 ns |
| 64 B | Encode: **23.6 ns**; heap 0 B<br>Decode: 25.6 ns; heap 0 B | Encode: 23.8 ns; heap 0 B<br>Decode: 25.9 ns; heap 0 B | Encode: 24.1 ns<br>Decode: **25.3 ns** | Encode: 2.93 µs<br>Decode: 1.16 µs | Encode: 75.3 ns<br>Decode: 95.1 ns |
| 512 B | Encode: 1.55 µs; heap 0 B<br>Decode: 514 ns; heap 0 B | Encode: **586 ns**; heap 47 KiB<br>Decode: **504 ns**; heap 40.2 KiB | Encode: 1.91 µs<br>Decode: 515 ns | Encode: 233 µs<br>Decode: 77.2 µs | Encode: -<br>Decode: - |
| 4 KiB | Encode: 39.6 µs; heap 0 B<br>Decode: 25.4 µs; heap 0 B | Encode: **28.8 µs**; heap 2.76 MiB<br>Decode: **24.9 µs**; heap 2.32 MiB | Encode: 105 µs<br>Decode: 25.7 µs | Encode: 15.2 ms<br>Decode: 5.05 ms | Encode: -<br>Decode: - |
| 64 KiB | Encode: 1.49 ms; heap 691 KiB<br>Decode: 931 µs; heap 548 KiB | Encode: **1.49 ms**; heap 691 KiB<br>Decode: **927 µs**; heap 703 KiB | Encode: 25.4 ms<br>Decode: 6.03 ms | Encode: 3.91 s<br>Decode: 1.3 s | Encode: -<br>Decode: - |
| 1 MiB | Encode: **35.4 ms**; heap 7.97 MiB<br>Decode: 24.9 ms; heap 7.33 MiB | Encode: 35.4 ms; heap 7.97 MiB<br>Decode: **24.8 ms**; heap 7.48 MiB | Encode: -<br>Decode: - | Encode: -<br>Decode: - | Encode: -<br>Decode: - |
| 4 MiB | Encode: **169 ms**; heap 31.3 MiB<br>Decode: 123 ms; heap 28.8 MiB | Encode: 169 ms; heap 31.3 MiB<br>Decode: **123 ms**; heap 29.4 MiB | Encode: -<br>Decode: - | Encode: -<br>Decode: - | Encode: -<br>Decode: - |

![Public encode and decode times on Apple M5 Pro](assets/graphs/m5-public.svg)

### AMD EPYC 9B45 (generic x86-64)

Rust 1.99.0 / LLVM 23.1.1, generic x86-64 with runtime CPU selection.
Process CPU time, 3 processes × 4 file copies, pinned to CPU 1.

| Payload | Auto | Auto + cache | No allocation | bs58 | five8 |
|---|---:|---:|---:|---:|---:|
| 32 B | Encode: **30 ns**; heap 0 B<br>Decode: 23.9 ns; heap 0 B | Encode: 30 ns; heap 0 B<br>Decode: 23.5 ns; heap 0 B | Encode: 30.1 ns<br>Decode: **22.9 ns** | Encode: 900 ns<br>Decode: 321 ns | Encode: 54.7 ns<br>Decode: 48.6 ns |
| 64 B | Encode: **31.6 ns**; heap 0 B<br>Decode: 44.8 ns; heap 0 B | Encode: 31.8 ns; heap 0 B<br>Decode: 44.9 ns; heap 0 B | Encode: 31.8 ns<br>Decode: **44.3 ns** | Encode: 3.87 µs<br>Decode: 1.24 µs | Encode: 115 ns<br>Decode: 128 ns |
| 512 B | Encode: 1.58 µs; heap 0 B<br>Decode: 836 ns; heap 0 B | Encode: **1.08 µs**; heap 47 KiB<br>Decode: **834 ns**; heap 0 B | Encode: 4.11 µs<br>Decode: 837 ns | Encode: 281 µs<br>Decode: 93.4 µs | Encode: -<br>Decode: - |
| 4 KiB | Encode: 53.3 µs; heap 0 B<br>Decode: **15.7 µs**; heap 20 KiB | Encode: **39.5 µs**; heap 89.5 KiB<br>Decode: 15.8 µs; heap 26.3 KiB | Encode: 241 µs<br>Decode: 40.4 µs | Encode: 18 ms<br>Decode: 5.87 ms | Encode: -<br>Decode: - |
| 64 KiB | Encode: 1.93 ms; heap 691 KiB<br>Decode: 897 µs; heap 536 KiB | Encode: **1.79 ms**; heap 691 KiB<br>Decode: **819 µs**; heap 536 KiB | Encode: 61 ms<br>Decode: 9.65 ms | Encode: 4.61 s<br>Decode: 1.49 s | Encode: -<br>Decode: - |
| 1 MiB | Encode: 41.1 ms; heap 7.97 MiB<br>Decode: 23.4 ms; heap 7.25 MiB | Encode: **40.9 ms**; heap 7.97 MiB<br>Decode: **22.7 ms**; heap 7.29 MiB | Encode: -<br>Decode: - | Encode: -<br>Decode: - | Encode: -<br>Decode: - |
| 4 MiB | Encode: 192 ms; heap 31.3 MiB<br>Decode: 115 ms; heap 28.7 MiB | Encode: **192 ms**; heap 31.3 MiB<br>Decode: **112 ms**; heap 28.7 MiB | Encode: -<br>Decode: - | Encode: -<br>Decode: - | Encode: -<br>Decode: - |

![Public encode and decode times on AMD EPYC 9B45 (GCP, generic x86-64)](assets/graphs/gcp-public.svg)

### WebAssembly on Apple M5 Pro (Node/V8)

Rust 1.99.1; Node 26.14.0 / V8 14.6.202.34; scalar Wasm, V8 elapsed time, 5 processes.

| Payload | Auto | Auto + cache | No allocation | bs58 | five8 |
|---|---:|---:|---:|---:|---:|
| 32 B | Encode: 24.9 ns; heap 0 B<br>Decode: 51.5 ns; heap 0 B | Encode: 25.3 ns; heap 0 B<br>Decode: 51.4 ns; heap 0 B | Encode: **24.9 ns**<br>Decode: 53.1 ns | Encode: 634 ns<br>Decode: 211 ns | Encode: 43.1 ns<br>Decode: **40.3 ns** |
| 64 B | Encode: 98.3 ns; heap 0 B<br>Decode: 134 ns; heap 0 B | Encode: 98.8 ns; heap 0 B<br>Decode: 137 ns; heap 0 B | Encode: 98.4 ns<br>Decode: 138 ns | Encode: 2.77 µs<br>Decode: 799 ns | Encode: **90.1 ns**<br>Decode: **123 ns** |
| 512 B | Encode: 3.85 µs; heap 0 B<br>Decode: 5.54 µs; heap 0 B | Encode: **2.77 µs**; heap 46.9 KiB<br>Decode: **2.48 µs**; heap 40 KiB | Encode: 7.37 µs<br>Decode: 5.61 µs | Encode: 234 µs<br>Decode: 71.5 µs | Encode: -<br>Decode: - |
| 4 KiB | Encode: 248 µs; heap 43.8 KiB<br>Decode: 178 µs; heap 34.2 KiB | Encode: **144 µs**; heap 2.76 MiB<br>Decode: **121 µs**; heap 2.32 MiB | Encode: 442 µs<br>Decode: 319 µs | Encode: 15.2 ms<br>Decode: 5.06 ms | Encode: -<br>Decode: - |
| 64 KiB | Encode: **6.84 ms**; heap 691 KiB<br>Decode: 5.43 ms; heap 549 KiB | Encode: 6.84 ms; heap 691 KiB<br>Decode: **5.42 ms**; heap 549 KiB | Encode: 115 ms<br>Decode: 81.1 ms | Encode: 3.88 s<br>Decode: 1.31 s | Encode: -<br>Decode: - |
| 1 MiB | Encode: 173 ms; heap 7.97 MiB<br>Decode: 141 ms; heap 7.33 MiB | Encode: **172 ms**; heap 7.97 MiB<br>Decode: **140 ms**; heap 7.33 MiB | Encode: -<br>Decode: - | Encode: -<br>Decode: - | Encode: -<br>Decode: - |
| 4 MiB | Encode: **841 ms**; heap 31.3 MiB<br>Decode: **693 ms**; heap 28.8 MiB | Encode: 841 ms; heap 31.3 MiB<br>Decode: 706 ms; heap 28.8 MiB | Encode: -<br>Decode: - | Encode: -<br>Decode: - | Encode: -<br>Decode: - |

![Public encode and decode times on Scalar WebAssembly on Apple M5 Pro (Node/V8)](assets/graphs/wasm-public.svg)

[Wasm SIMD128 results](docs/performance.md#wasm-simd128) use separate builds.

## Encode and decode

Configure `Base58`, then choose owned or borrowed output:

```rust
use faster_base58::Base58;

const BASE58: Base58 = Base58::bitcoin();

let data = [0u8; 21];
let text: String = BASE58.encode(&data).into_string();
assert_eq!(BASE58.decode(&text).into_array::<21>().unwrap(), data);
let mut buffer = [0; BASE58.max_encoded_len(21)];
assert_eq!(BASE58.encode(&data).onto(&mut buffer).unwrap(), text);
```

`Base58` is a small `Copy` value and can be a constant.
These examples use `unwrap()` for brevity; handle errors in application code.

Encoding provides `.into_string()`, `.into_vec()` (ASCII bytes), and `.onto()`
(borrowed `&str`). Decoding provides `.into_vec()`, `.into_array::<N>()`, and
`.onto()` (borrowed `&mut [u8]`). Input can be borrowed or owned. Decoded input
implements `AsRef<[u8]>`: strings and raw bytes work, and bytes need no UTF-8
validation first. Owned output methods require `alloc` (enabled by
default). Borrowed output and exact arrays are available with either allocation policy.

```rust
use faster_base58::Base58;

const BASE58: Base58 = Base58::bitcoin();
let input = [0, 1, 2, 3];
let mut text_buffer = [0; BASE58.max_encoded_len(4)];
let mut byte_buffer = [0; 4];
let text = BASE58.encode(input).onto(&mut text_buffer).unwrap();
assert_eq!(BASE58.decode(text).into_array::<4>().unwrap(), input);
assert_eq!(BASE58.decode(text).onto(&mut byte_buffer).unwrap(), input);
```

`BASE58.max_encoded_len(n)` bounds encoded output; exact result capacity also
works. Plain decoding needs at most one output byte per input text byte. Leading
zero bytes round-trip as leading `'1'` characters. `.into_array::<N>()` requires
exactly `N` bytes: shorter results return `InvalidLength`, longer ones `BufferTooSmall`
(decoding stops when the array is full, so the actual length is not known).

Invalid-character indices are byte offsets into the input. `Error` is `#[non_exhaustive]`;
downstream matches need a wildcard arm. Errors implement `Display` and
the standard error trait. Successful calls leave the unused output tail untouched;
on errors, output contents and error precedence are unspecified. Conversion timing
depends on input values and length; these functions are not constant-time.

## Optional Base58Check

Enable `features = ["check"]` to add Bitcoin's four-byte double-SHA-256 checksum.
This enables an optional `sha2` dependency without requiring `std`. With the
feature disabled, normal dependencies do not include SHA-256. Select checking
on a configuration:

```rust
use faster_base58::Base58;

const CHECK: Base58 = Base58::bitcoin().with_check();

let data = [0u8; 21];
let text: String = CHECK.encode(&data).into_string();
assert_eq!(text, "1111111111111111111114oLvT2");
assert_eq!(CHECK.decode(&text).into_array::<21>().unwrap(), data);
let mut bytes = [0u8; 21];
assert_eq!(CHECK.decode(&text).onto(&mut bytes).unwrap(), data);

const VERSIONED: Base58 = Base58::bitcoin().with_check_version(0);
let text = VERSIONED.encode([0u8; 20]).into_string();
assert_eq!(VERSIONED.decode(&text).into_array::<21>().unwrap(), data);
```

`.with_check()` hashes the input as supplied. `.with_check_version(v)` is
asymmetric by design: encoding prepends `v` to the payload, while decoding
requires `v` as the first data byte and **retains** it in the output (so
decoding an encoded `N`-byte payload yields `N + 1` bytes). The version is
included in the checksum. Setters replace the previous
setting; `.with_check()` clears any configured version. Versions are one byte;
multi-byte prefixes, such as BIP32's four-byte extended-key version, are part of
the payload: use `.with_check()` and keep them in the data.

Checked decoding removes the checksum. Errors distinguish `MissingChecksum`,
`InvalidChecksum`, and `InvalidVersion { expected, actual }`; `actual: None`
means valid empty data has no version byte. These variants and setters are gated
by `check`. Checksum verification precedes version validation.

`CHECK.max_encoded_len(n)` includes checksum and any inserted version. Checked
decoding with `.onto()` or `.into_array::<N>()` needs room only for the returned
data (including a retained version): the checksum is held on the stack, and the
unused output tail stays untouched. Neither direction allocates a temporary frame;
normal codec workspace still applies to large inputs, and hashing adds work.
Enabling the feature does not select checking for plain configurations.

## No internal allocation

Disable default features to exclude allocating backends and owned output methods:

```toml
faster-base58 = { version = "0.2", default-features = false }
```

The same `Base58` buffer and array methods then make no heap
allocations, including first calls and error paths. Encoding uses fixed tables for
32/64-byte frames and batched conversion elsewhere; decoding uses tiny/batched
conversion. General large inputs take quadratic time. The optional `check` feature
works with either policy. `cache` and development-only `__internals` enable `alloc`.
Cargo features are additive: any dependency that enables `alloc` enables it for
all consumers of that crate instance. Dropping an owned input can still call its
allocator; borrow inputs when counting all allocator operations.

## Optional caching

Add `features = ["cache"]` to retain reusable tables and enable `std`. Caching is
off by default and changes algorithm selection. Enabling it allocates no heap
storage until a conversion needs tables. Those tables remain for the process
lifetime; retention depends on input sizes, CPU and call history. Warm timings
exclude first-use setup. See [cache and memory costs](docs/performance.md#cache-and-memory).

| Cache family | Maximum retained heap payload across production classes |
| --- | ---: |
| Encoding and decoding Matrix tables | 18,617,760 B (17.8 MiB) |
| NTT twiddles | 983,016 B (960 KiB) |
| **Combined** | **19,600,776 B (18.7 MiB)** |

This is retained table capacity, **not a limit on total active heap**: per-call
scratch, larger owned tables, allocator overhead and concurrent calls add to it.
The static headers of the cache families take 1,720 bytes when present. None of
these figures measures RSS. [Memory and algorithm details](DESIGN.md#heap-stack-and-cache-costs).

## Linked size

Code and readonly/data section bytes **above a matching empty consumer**, from
the same fat-LTO builds as the timing figures, with both directions reachable.
These linked-consumer sizes include associated code and metadata. BSS, retained
heap, stack and Wasm linear memory are separate costs.
[Full size accounting and LTO-off results](docs/performance.md#linked-size-and-compact).

| Consumer | M5 code / readonly | x86-64 code / readonly | Wasm code / data section |
|---|---:|---:|---:|
| Auto | 61.8 KiB / 21.9 KiB | 284.0 KiB / 34.5 KiB | 79.2 KiB / 14.0 KiB |
| Auto + cache | 71.1 KiB / 25.3 KiB | 286.1 KiB / 36.4 KiB | 88.9 KiB / 15.2 KiB |
| No allocation | 10.4 KiB / 10.5 KiB | 21.3 KiB / 14.2 KiB | 14.8 KiB / 9.4 KiB |
| bs58 | 1.4 KiB / 0.9 KiB | 2.0 KiB / 0.9 KiB | 2.7 KiB / 0.7 KiB |
| five8 | 11.8 KiB / 2.0 KiB | 11.8 KiB / 1.7 KiB | 10.0 KiB / 1.6 KiB |

On x86-64, `features = ["compact"]` keeps eight IFMA kernel widths instead of
twelve. This reduces linked code and uses more chunks for some multiplications.
It preserves the API and allocation contracts; the speed tradeoff depends on
operand size. Other production targets do not use these IFMA kernels.

## Development and license

[CI.md](CI.md) lists the CI jobs and their local commands (most suites need
`--features __internals`; checksum suites need `check`).
[CORRECTNESS.md](CORRECTNESS.md) describes the differential/property tests,
sanitizer fuzzing, Miri, scoped proofs and remaining gaps.
[DESIGN.md](DESIGN.md) explains algorithms, dispatch and resource costs. The
`__internals` feature exposes unstable backend controls for tests and benchmarks;
applications need neither. Benchmarks compare bs58, basexx, fixed-length five8 and
a development-only Malachite adapter.

Implementation influences, algorithm references and upstream licenses are listed
in [REFERENCES.md](REFERENCES.md).

Licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE), at your option.

### Experimental constant-time fixed-size API

Enable `constant-time` and call `Base58::bitcoin().constant_time()` for 32- and
64-byte values. Calling it with a checksum or version configured panics. Use
`ct.encode(&bytes).padded()` and `ct.decode::<32>(&field).padded()` for a
32-byte payload. Choose `.canonical()` on both sides for ordinary text.
The numeric representation is exactly 44 or 88 ASCII bytes; it is not ordinary
Bitcoin Base58 when additional leading ones are present. Canonical wrappers
provide explicit length declassification. Decoders return `ctutils::CtOption`.
The feature does not require `alloc` or `std`. See [the security and verification
notes](docs/constant-time.md); this is not yet an audited constant-time guarantee.
