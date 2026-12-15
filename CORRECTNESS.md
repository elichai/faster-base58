# Correctness and verification

The checks use independent conversion oracles, property tests, native sanitizers,
Miri and Kani. They do not prove arbitrary-length conversion or every SIMD
instruction. See [DESIGN.md](DESIGN.md) for the implementation and [CI.md](CI.md)
for CI jobs and local commands.

## Optional x86 VBMI parsing

The x86 Miri kernel suite runs `matrix::x86::tests::vbmi_matches_portable`
with AVX-512 enabled. It compares validation and radix groups with the
portable parser and checks guard words around the destination, including
partial heads. Run the ordinary matrix tests with `RUSTFLAGS="--cfg vbmi_decode"`
to exercise dispatch on capable hardware. The direct kernel test skips
on unsupported CPUs. Interpreter results establish no native timing bound.

## Recorded check scope

[CI](.github/workflows/verification.yml) is the record for each commit; a passing
job establishes only the checks and platforms it executes. This revision passes, on the M5, the debug and
release `__internals` suites with and without `cache` (512 cases per property), the
`check` and no-allocation lanes, documentation tests, the 16 MiB radix boundaries
(both policies) and the `2^23`-point transform test. On a Zen 5 host with AVX-512
IFMA and VBMI it passes the `__internals` suites with and without `cache` with
`BASE58_REQUIRE_IFMA=1`, so the native AVX-512 kernel tests run instead of skipping.

## Public contract

The default-on `alloc` feature enables allocating backends and owned results.
`cache` and `__internals` imply `alloc`. Allocation-free public tests run with
`--no-default-features --features check`.
The downstream API checker also checks owned/check method availability and
rejects the removed free functions, `Encoder`/`Decoder` types, and `no_alloc` module.
README examples run as doctests with `alloc` and `check` enabled; they are not
doctested without those features.

- The alphabet is Bitcoin Base58. Leading zero bytes become leading `'1'`s.
- Exact output capacity suffices. Successful calls leave the unused tail intact.
  Buffers may change on error. Invalid-input versus insufficient-capacity error
  precedence is unspecified when both apply.
- Decoding accepts strings or raw bytes; bytes need not be UTF-8. Invalid-character
  indices are **byte** offsets. `.into_array::<N>()` requires exactly `N` bytes;
  shorter results return `InvalidLength`, longer ones `BufferTooSmall`.
- Without `alloc`, conversion performs no allocator operations, including first
  calls and errors. Borrow input to exclude allocator calls from dropping owned
  input. With `alloc`, conversion may allocate workspace even with caller-provided output. Allocation
  failure can abort; conversion errors do not represent allocation failure.
- Work and dispatch depend on values and lengths. The crate is not constant-time.
  Transform and fuzz bounds are not maximum input lengths.
- `Base58` configurations are reusable constants. They convert only
  at terminal methods. The optional `check` feature adds Base58Check: first four
  bytes of double SHA-256 over data including any version prefix. Decoding checks
  the checksum before the requested version, removes only the checksum, and retains
  the version. Valid empty data is accepted without a version requirement.
- Checked borrowed output requires only data capacity. A separate four-byte
  checksum segment is held internally, leaving the entire unused output tail
  untouched on success. Checked arrays use the same split destination with a
  plain stack array and report shorter data as `InvalidLength`, longer data
  as `BufferTooSmall`. `Error` is non-exhaustive; downstream matches must retain
  a wildcard arm, including when enabling feature-gated checksum/version errors.

## Tests and independent references

| Check | What it exercises |
| --- | --- |
| [Configurable codec](tests/builders.rs) | Const configuration, owned/borrowed inputs, plain codec agreement, known Base58Check answers, bs58 differential properties, version insertion/validation/retention, empty/truncated/corrupted frames, large-frame checksum-before-version errors across shared backends, exact data capacity with a separate checksum segment, staged encoding across AVX2 radix boundaries, and untouched guards/tails |
| [Public properties](tests/public_properties.rs) | Independent integer/radix conversion, zero prefixes, exact/short/oversized buffers, Unicode error indices, repeated output and dispatch history |
| [Bitcoin Core vectors](tests/bitcoin_core.rs) | 21 pinned known-answer vectors, zero extensions to 32/64 bytes, short output, preserved tails, and explicit strict whitespace/NUL rules; internal wrappers run when enabled |
| [Owned decoding](tests/owned_output.rs) | Maximum digits at capacity and dispatch boundaries, arbitrary digits, long zero prefixes, independent scalar values and byte offsets of late invalid characters |
| [Backend properties](tests/properties.rs) | Every registered encoder/decoder, portable controls, tuned leaves and thresholds, malformed text, recursive and NTT boundaries |
| [Scalar oracle](tests/support/scalar.rs) | Simple `u128` conversion for up to 16 significant binary bytes, with arbitrary leading zeros; independent of production limb arithmetic |
| [Shared oracle](tests/support/mod.rs) | bs58 up to 2,048 bytes, then Malachite's [subquadratic conversion](tests/support/reference.rs), which calls nothing from this crate; a property checks that they agree up to 8,193 bytes, including invalid and non-ASCII bytes. Round trips expect the original bytes back, without a decode oracle |
| [Residue oracle](tests/support/residue.rs) | Confirms every successful oracle result in linear time: equal zero prefixes, then equal values modulo three 61-bit safe primes unrelated to the NTT moduli. A wrong value passes only if its error is a multiple of their product (above 2^182); one-digit and one-byte changes never pass. A property checks that it accepts the bs58 encoding and rejects one-element insertions, removals and replacements of text or bytes |
| [Large radix oracle](src/encode/tests.rs) | Independent Malachite `Natural` conversion plus bs58 comparisons; the [multiplier adapter](tests/support/malachite.rs) shares our conversion tree and is not an independent end-to-end oracle |
| [Allocation contract](tests/no_alloc.rs) and [preflight](tests/resource_preflight.rs) | Allocation, zeroed-allocation, reallocation and deallocation counters; cold/success/error paths, checked array storage, no extra check-frame allocations versus ordinary codec workspace, and impossible-buffer rejection before table construction |
| [Public heap probe](scripts/resource_report.py) | Fresh-process cold/warm public borrowed conversions; exact independent integer fixtures, unchanged inputs, output tails and guards; allocation-flow balance, empty/no-allocation controls and caller-buffer exclusion. Per-payload measurements and their limits are in the [performance guide](docs/performance.md#cache-and-memory) |
| Native kernel tests | Scalar/vector agreement, carry bounds, table coefficients, prepared/wrapped products, exact scratch, offsets and canaries, ISA guards |
| Concurrency tests | Cold Matrix initialization, shared tables and eight-thread NTT cache/history reuse |
| [Radix boundaries](tests/radix_boundaries.rs) | Malachite public-API oracle, leading zeros, exact/short buffers and guards on AArch64 NEON, x86-64 (the radix route needs AVX2 or AVX-512F there) and Wasm, around each target's minimum and utilization rule; normally ignored 16 MiB−1 / 16 MiB / 16 MiB+1 cases run explicitly in ARM release CI |
| [Public API](tests/api.rs) and [tiny inputs](tests/tiny_inputs.rs) | Borrowed/owned agreement, exact arrays, zero prefixes and capacities at dispatch boundaries, standard error traits; every byte and short text against bs58 with byte offsets |
| [Cold Matrix tables](tests/matrix_cold.rs) and [Miri entry points](tests/miri.rs) | First decodes from several threads in a fresh process; buffer cases split for the Miri runner |

Divide-and-conquer decoding validates the whole input before arithmetic. Its
Horner leaf parser relies on that invariant; tests that pass invalid input
directly to this internal helper check its debug assertion only when debug
assertions are enabled. Public malformed-input tests run in both profiles.

Radix allocation tests bound allocation requests and peak requested live bytes at
1/4 MiB and guard both ends of the output. A forced owned-NTT case checks one allocation
per prime plus the packed conversion arena, without prepared spectra or reallocations.
Scratch tests enumerate every plan through the transform limit and retain the
running workspace maximum, including alignment and recursion requirements.
The prepared-length envelope also checks exact-sized split and blocked products
against Karatsuba with guard limbs and tests the recursive scratch inequalities.
Its algebraic reduction is checked against the complete unsimplified envelope
for every operand length through `2^21` and every prepared log (a reduced length
range under Miri), plus split and representable-linear-boundary cases.
Product tests check poisoned output and the live low-child
prefix consumed by fused carry. Forced best/portable radix hooks participate in
unit, property and fuzz backend lists; their out-of-domain fallback is checked.

Matrix leaf tests check mixed-digit heads of widths one through four without
padding and widths two and four with padding, including leading padding digits,
exact/short buffers, guard bytes and the unwritten output tail.

Paired batched encoding is checked against two sequential updates for stored-limb
lengths 0–9, zero and maximal carries, and untouched spare slots. Schoolbook
division tests recover a constructed quotient and remainder for normalized
divisors of 2–16 limbs, zero/maximal/random quotients, and remainder `v - 1`.
Radix quarter-carry tests compare a serial oracle for lengths 0–65 and every
addend-prefix length, including maximal coefficients and guarded output. Separate
cases pass a carry into nonzero tails and propagate correction across all quarters.

The whole-limb formatter's `ten_digits_matches_division` test compares serial
division at both domain ends, radix boundaries and 10,000 seeded values; that is
not exhaustive coverage of the `58^10` domain.

Property strategies cover arbitrary binary data, valid Base58 strings and valid
UTF-8 containing malformed Base58. The public decoder also takes raw bytes; the
builder tests, heap-free tests and `decode_all` fuzzer pass invalid UTF-8 to it. bs58 0.5.1 supplies an additional oracle up to 2,048 bytes, including
first-invalid indices; Malachite replaces it above that length. Canary checks surround the passed output slice; they do not assert
unspecified error-buffer contents. Unit tests also cover MiB conversions, all-one
carry patterns, powers, small exhaustive inputs, all legal NTT scale lengths and the
partial-word store at every length from 0 to 8 bytes, with guard bytes.
The `tests` coverage flag includes unit and property suites. Direct unit tests
cover supported ISA kernels that runtime dispatch may bypass on a given runner.

CI runs native x86-64 and arm64 Linux tests, compact variants, big-endian
PowerPC64 under QEMU, 32-bit tests, Wasm SIMD128 and MSRV checks. Native properties
use 512 cases; PowerPC64 uses 128. The x86-64 debug rows use `cargo test` to exercise
shared process state; most other unit/integration rows use Nextest. Documentation
and ignored large-boundary tests use `cargo test`. Toolchains are pinned in
[rust-toolchain.toml](rust-toolchain.toml) and
[ci/nightly/rust-toolchain.toml](ci/nightly/rust-toolchain.toml).
[CI.md](CI.md#test-jobs) lists the complete matrix and commands.

The `proptest_coverage` job uploads all library unit and integration suites,
including direct SIMD kernel comparisons, builder/error contracts and cold-cache
preflight tests, with `check` and both cache policies. The native x86 row also
enables `compact`. Each row uploads a separate no-allocation public-suite report.
Coverage does not include ignored large-boundary tests, unsupported ISA paths or
compile-time evaluation. A generic CPU build still performs runtime dispatch;
it does not force every dispatch branch. [CI.md](CI.md#fuzzing-and-coverage-jobs)
gives the report commands and file filters.

The SIMD inlining job compares out-of-line crate and `core::arch` functions with
[check_simd_inlining.txt](scripts/check_simd_inlining.txt) for generic x86-64 and
arm64 Linux, under default, cache and compact policies. Both additions and missing
entries fail the check. It reads symbols, not the work inside inlined bodies.
See [CI.md](CI.md#test-jobs) for build prerequisites and commands.

The x86 AVX2 Matrix parser has unit tests against the portable parser: random,
all-`'z'` and one-invalid-byte strings at lengths 0–100 and around the 32-byte
block and head, and every byte value at every position of 31, 32, 33 and 64
characters (validity flag against the lookup table, groups when valid). They print
a skip line on CPUs without AVX2.

Wasm SIMD128 kernels build only with `+simd128` and have unit tests against the
portable kernels: exact NTT kernels and lane arithmetic, Matrix parsing (every byte
value at every block position) and panels, 64-byte column sums and whole encodes
(including split-carry fallbacks), and character packing of every column value.
They run under a WASI engine together with the rest of the library unit tests. The
`wasm_simd128` CI job runs them with wasmtime 50.0.1 and `__internals,cache`
features, and the public radix boundaries with and without `cache`; default
features and scalar Wasm were also run locally. WASI preview 1 cannot spawn threads or
processes, so those tests are skipped, and `should_panic` tests are ignored there
because Wasm panics abort. [CI.md](CI.md#test-jobs) gives the local commands.

## Fuzzing and sanitizers

The [CT differential targets](fuzz/README.md#constant-time-api) use bs58
as a numeric and canonical oracle. Their ISA smoke replays test correctness
only. Secret-dependent timing needs separate analysis.

The [two general differential targets](fuzz/README.md) compare all backend
wrappers and both allocation policies: values, capacities, suffixes, canaries, owned
helpers and malformed input. Decode also maps bytes to valid digits and inserts
invalid ASCII or multibyte characters, including late positions. Encode's mutator
also mutates base-58 digits, and `zero-run-*` seeds start it with long runs of the
zero digit; this reaches zero leaves and subtrees of the encoders' division tree,
which random bytes almost never do. The shared
oracle switches from bs58 to Malachite above 2,048 bytes, so large inputs do not
pay for a quadratic oracle. The quadratic `batched` and `no-alloc` hooks run only
up to 8,193 bytes or characters; `large_inputs_round_trip` and
`large_inputs_match_batched` check them at 200,001 bytes and 300,001 characters.
Results above that size check exact or oversized slices, alternating by input.
Named boundary replay covers larger recursive kernels.

`check_all` (feature `check`) compares Base58Check encoding and decoding with
bs58's checksum validation plus an independent version rule, with and without a
version, for valid, changed and arbitrary text. It checks exact/short/oversized
slices, tails and canaries. Payloads up to 8,193 bytes encode to about 11,200
characters, so decoding the encoded frame can reach every checked encode and decode
backend; changed frames and arbitrary text share that budget. It participates in
the stored corpus, nightly mutation and merge, ASan replay and source coverage,
as well as the manual fuzz dispatch, with the `check` feature enabled.

General target budgets are 65,537 binary bytes and
`max_encoded_len(65_537) = 89,502` decode bytes. Inserted invalid bytes or
multi-byte UTF-8 sequences can extend decoded inputs by 1–4 bytes. These budgets are not format limits or coverage of
every transform size. The 8,193-byte native mutation cap does not reach real NTT
thresholds on the IFMA host; large boundary replay, MSan and Miri do exercise NTT.

`mul_all` directly fuzzes bigint multiplication and NTT primitives (`mul_with`,
`ntt_mul`, `ntt_mul_wrapped`, including squaring, unbalanced `mul_blocks`,
capped-`max_log` recursive `split`, and exact garbage-filled scratch buffers) on
two arbitrary `u64` limb slices up to 16,384 raw bytes against
`malachite_nz::Natural`.

The optional `encode_full_width` target expands `&raw[1..]` into 256 KiB or 1 MiB
of significant bytes with the first significant bit set (optionally prepending
1,024 leading zero bytes via `raw[0]` bit 5). It selects one of the seven
eligible $O(n \log n)$ encoders (`auto`, `ntt`, `ntt-cached`, `radix`,
`radix-portable`, `ntt-portable`, `malachite`) from `raw[0]` bits 0..5 and checks
encoding against Malachite's independent conversion and the residue check,
exceeding native IFMA NTT thresholds at 256 KiB and reaching owned `log19`
twiddles above `CACHE_MAX_LOG = 18` at 1 MiB. Its default-policy native
careful-ASan stage is **unverified**. This structured domain does not include
every value at either width.

The structured expander uses `raw[0]` as a dedicated control byte and `&raw[1..]`
as the payload seed, retaining periodic cases and deterministic SplitMix64
pseudorandom tails. This broadens the data shapes without claiming full entropy or
exhaustive large-value coverage.
`decode_full_width` checks 128 KiB and 2 MiB of text, including quarter-width
leading-zero runs, against the independent Malachite and residue oracles across
the $O(n \log n)$ decoders eligible at that width (`auto`, `ntt`, `ntt-cached`,
`ntt-portable`, `malachite`), selecting the backend from `raw[0]` bits 0..5 and
checking malformed raw bytes separately. `decode_all`
also checks fixed-capacity `into_array` results on bounded prefixes.

Direct arithmetic tests cover the all-ones zero representative, the CRT second
end-around carry, and reciprocal/division boundaries. The zero-estimate arm after
a nonzero high dividend is impossible under the reciprocal bound and is removed;
the argument is recorded beside `divide`. Wrapped multiplication remains tested
even where a public conversion uses the prepared-power variant instead.

Campaign callback counts include initial corpus processing and possible repeats;
they are not distinct mutations or seed-file counts. Full-width stages and all
nightly corpus targets require
a positive post-initialization mutation-attempt count from libFuzzer's corpus
statistics. Keep bounded mutation campaigns separate from large boundary replay.
Nightly corpus campaigns use all deterministic seeds and at most 16 stored inputs
per general target (at most 4 per full-width target), selected reproducibly by run
ID. The complete stored corpus remains in the coverage replay, merge and candidate
replay checks.

The shared corpus on the `fuzz-corpus` branch is minimized by libFuzzer merge
in each of the four generic-CPU replay builds without ASan, then combined
([corpus guide](docs/fuzzing-corpus.md)). It preserves each build's
edge-counter coverage of the inputs it saw and retains every stored input.
Value-profile-only additions can be omitted by the merge, which does not use
the value profile; the candidate still has to pass the ASan replay.

Passing Rust/std MSan tests does not close the full libFuzzer/MSan campaign gap.
No sanitizer runtime was patched to obtain the passes. TSan does not fully model
atomic fences or inline assembly; its results supplement the other checks.

## Miri

Supported tests use strict provenance; selected paths also run with Tree Borrows
and a different seed. Stock `nightly-2026-11-29` Miri covers portable
recursive/prepared/wrapped arithmetic, fixed encoders, exact scratch, supported
SSE4.1/AVX2/NEON panel operations, AVX2 Matrix parsing, and all nine x86
AVX-512/IFMA/VBMI probes, kernels (including `compact`) and buffer cases across
both cache policies and both alias models.
Miri executes MIR: it does not verify LLVM auto-vectorization or emitted native
instructions. Native sanitizer and oracle tests remain necessary.

Six AArch64 NEON LLVM intrinsics still lack shims in stock `nightly-2026-11-29`:

| Target | Missing intrinsic |
| --- | --- |
| AArch64 | `llvm.aarch64.neon.srshl.v4i32` |
| AArch64 | `llvm.aarch64.neon.vsli.v4i32` |
| AArch64 | `llvm.aarch64.neon.vsli.v8i16` |
| AArch64 | `llvm.aarch64.neon.tbx1.v16i8` |
| AArch64 | `llvm.aarch64.neon.tbx4.v16i8` |
| AArch64 | `llvm.aarch64.neon.shsub.v4i32` |

[Minimal probes](tests/miri_intrinsics.rs) isolate them (along with the nine x86
probes now verified on stock Miri). The workflow's `extended_miri` input runs the
unsupported AArch64 probes through [miri-extended.sh](scripts/miri-extended.sh)
and reports the missing shims. It is off for normal CI.

The [pinned development interpreter](ci/miri/README.md) supplies the missing
AArch64 NEON shims without changing library dependencies. Its reviewed patch
preserves the maintainer's shift and table-lookup implementations, and adds
signed halving subtraction for NEON NTT. Signed extrema and negative odd
differences agree with native ARM execution. Custom-interpreter results remain
separate from stock results. The runner checks exact test selection and splits
all 14 original buffer cases across processes to bound interpreter memory.

In `miri_x86_avx512` (stock Miri) and `miri_custom` (development Miri, AArch64),
Tree Borrows covers full suites under both cache policies and Stacked Borrows
covers kernels; `compact` x86 kernels run under both models and policies on stock
Miri. All 14 buffer cases run separately; no ISA-skip output is
accepted. SIMD multiplication uses owned tables; native oracle and cache-history
tests supply broader shared-transform coverage. These are concrete executions,
not native hardware execution or complete-domain proofs.

## Kani proofs

The proofs use Kani 0.68.0 and CBMC 6.11.0. Repeated bodies are not
additional proofs. Memory, overflow and unwinding checks remain enabled; finite
loops have explicit bounds. Required harnesses use 60/180/360-second budgets.

| Obligation family | Proven domain or property |
| --- | --- |
| Tiny production conversion | Every one-byte encoder value and capacity 0–3; every two-byte input (including non-UTF-8) and capacity 0–3; alphabet and lookup round trips |
| Generic batched decoding | All `58^2` valid two-digit strings and capacities 0–3; numeric value, leading zeros, errors and output canaries |
| Parsing | All 256 lookup entries; validity through four bytes, zero split through eight, partial chunks through nine; full ten-byte numeric value and invalid rejection by verified composition |
| Limb arithmetic | Full-width two-limb carry/borrow; one-limb multiplication; single radix updates; three limbs folded into one modulo `2^64 - 1` |
| Barrett estimate and reciprocal lower bound | Scalar production multiplication/extraction gives a positive estimate for every nonzero one-limb high dividend and every two-limb reciprocal at least `β = 2^64` (`qn = 1`). Actual `reciprocal` returns at least `β` for every normalized one-limb divisor. These are separate obligations, not a proof of general divisor construction or division. |
| NTT scalar operations | Reduction for every `i32`, normalization in `(-q,q)`, loading for every `u32`, all three primes; plan bounds and scale at every power-of-two length 1 through `2^23`; both forward butterfly kinds for every input in their ranges and every balanced twiddle (outputs below `1.25 q` and `1.9 q`) |
| Matrix / IFMA models | Two-column carries; eight-column radix-52 carry; 13 limbs ↔ 16 radix-52 digits through a scalar vector model |
| Capacity | Actual encoded-bound safety, coverage of input count, endpoint saturation and full adjacent monotonicity; owned decoded-bound arithmetic and safe prefix addition for every 64-bit `usize` |
| Paired update safety | Full-width stored limb and nonzero top, two spare limb slots, both digits below `58^10`: interleaved and sequential updates succeed; numeric equality remains open. The harnesses use one or two limbs, so the four-limb loop body is covered only by tests (lengths 0–9 against sequential passes) |

The parser composition checks the unchanged production parser. Its digit-range
and split/Horner contracts are separately proved. Adjacent capacity monotonicity
uses separately proved affine, clamp and actual-function product contracts.
The logarithmic argument connecting either capacity bound to actual conversion
length remains outside Kani's scope. Scalar models do not prove emitted SIMD,
arbitrary-length conversions or concurrent-cache correctness. The forward stage
schedule that chains the proved butterflies is checked by tests and by debug
assertions in the portable kernel, not by Kani.

Wider paired numeric equality, encoder split/step and fixed carries, actual
Barrett division and the public borrowed-array wrapper remain unresolved.
The positive-estimate query with exactly two significant high limbs and the
`Divisor::new` inverse bound for any normalized one-limb value with zero shift
are also open: each exceeds its 60-second budget with its selected solver; the
construction query additionally hits CBMC's SMT-lowering failure with Z3. That
query supplies the normalized value directly, not through the power table.
Newton/from-square reciprocal construction and arbitrary-length estimate
positivity remain outside the completed domains.
Timed-out or untranslated queries are neither counterexamples nor proofs.
[The open runner](scripts/kani-open.sh) selects ten distinct unresolved queries.

## Reproduce and update checks

[CI.md](CI.md) lists every CI job and repository script with its trigger,
platforms, prerequisites, host limits and local commands.

When code changes, record the tested source, tool versions, features, target,
actual execution host and selected tests. Distinguish compiled, executed,
unsupported, skipped and incomplete checks. Require a nonzero test selection,
and require ISA execution where a row claims SIMD coverage. Preserve proof
domains, overflow checks and unwinding assertions when changing solver settings.
Update the dated scope above after fresh checks; documentation edits alone do
not refresh a prior result. For performance and memory work, use the separate
[measurement workflow](docs/performance.md).

## Remaining work

1. Upstream the six remaining AArch64 NEON Miri shims. Keep stock and
   development-interpreter results separate, including strict provenance and both
   alias models.
2. Discharge the wider Kani obligations through further decomposition. There is
   no arbitrary-length end-to-end proof of each backend.
3. Complete the default full-width native ASan stages. Repair or
   replace the libFuzzer/MSan integration before claiming MSan fuzzing.
   Continue longer campaigns and inspect coverage gaps; all completed campaigns
   are finite. Host dispatch selects the best supported x86 kernels. The
   [fuzz-only ISA ceilings](fuzz/README.md#x86-isa-ceilings) let separate processes
   select AVX2 NTT kernels, the AVX2 fixed-width encoder and SSE4.1 matrix panels
   on an AVX-512 host. CI replays a fixed smoke set under both ceilings and both
   cache policies. Full-corpus replay and mutation use host dispatch; sustained
   capped campaigns remain manual. Hosted CI does not guarantee AVX-512 for its
   host rows; keep native AVX-512 validation separate.
4. Run the native AVX-512 kernel tests on AVX-512 hardware in every CI run.
   `mul_ifma::tests::avx512_matches_reference` needs AVX-512F and IFMA;
   `ntt::avx512::tests::avx512_matches_portable` needs AVX-512F. Without the
   feature, each prints `skipped:` and passes; with `BASE58_REQUIRE_IFMA` set, each
   fails instead. Both compile only for x86-64, so CI can run them only in the
   x86-64 rows of `tests` and `compact`; the
   `native_sanitizers` memory rows also run `avx512_matches_reference`. No CI job
   sets the variable: `native_sanitizers` does not pass `--require-ifma`, and the
   custom Miri runner sets it but `ci/miri/coverage.json` selects neither test.
   The kernels therefore execute in CI only when a hosted runner has the features,
   and a skip passes. The IFMA-only dispatch arms also run only on such a runner.
5. Repeat deployment-specific performance, peak memory and linked-size checks
   using [the measurement guide](docs/performance.md).
6. Resolve any confirmed source-adaptation notice obligations described in
   [REFERENCES.md](REFERENCES.md), and make an explicit release decision after CI.

### Experimental fixed-width conversions

See [the timing contract](docs/constant-time.md). Run the integration tests with
`--no-default-features --features constant-time --test constant_time` and the
unit tests with `--features constant-time --lib ct_` for forced x86 backends
where supported. The Kani harness `ct_column_bounds` (enable `constant-time`)
checks the column and boundary bounds, without modelling code generation.

The scalar Kani suite in `ntt::proofs` checks the full-width two-limb add
and subtract tail against u128, and a two-block end-around fold. Neither
lemma models SIMD or establishes timing behavior.

The radix carry tests compare the fixed and ordinary policies with a serial
oracle, including partial quarters. See [the timing guide](docs/constant-time.md)
for the scope of the separate `ct_radix_digit` proof.

The internal [numeric trees](docs/constant-time.md#padded-numeric-trees)
have differential tests against `bs58` for random bytes and alphabet text,
all-zero and maximal blocks, partial widths and invalid positions. Run
`cargo test --locked --features constant-time,__internals --test constant_time`.
The scalar proofs do not cover the full conversion trees.

The fixed-width decoder tests all 256 values in each packed lane and
compare portable and dispatched accumulation across partial blocks.
The SSE4.1 test forces its parser after feature detection and checks
every byte at every position around both 16- and 32-byte boundaries.
The [linked review and taint driver](docs/constant-time.md#linked-checks-and-taint-boundary)
supplement arithmetic checks and do not establish constant-time behavior.
