# Differential fuzzing

`encode_all` and `decode_all` compare configured Auto, the internal heap-free kernels, and the backends exposed by `__internals`
with an independent oracle: `bs58` up to 2,048 bytes, and above that
[Malachite's subquadratic radix conversion](../tests/support/reference.rs), which
calls nothing from this crate. `bs58` is quadratic and takes seconds per 64 KiB
input. A property test checks that the two oracles agree on both sides of the
switch. A [linear-time residue check](../tests/support/residue.rs) confirms each
successful oracle result: equal zero prefixes and equal values modulo three
fixed 61-bit primes. Each backend runs only inside its explicit significant-length
domain: `matrix` and `matrix-portable` are bounded by their table limits (8,192
bytes / 5,632 characters) without delegating upward, `batched` and `no-alloc` run
up to 8,193 bytes or characters (unit tests check them at 200,001 bytes and
300,001 characters), `dc` (Karatsuba) runs up to 65,537 bytes / 89,502 characters,
and larger backends skip redundant small-input batched fallbacks. Fuzz callbacks
allocate exact-sized output buffers (leaving ASan heap redzones exposed at both
ends), run one full conversion per eligible backend (alternating exact and +17
slack with untouched-tail canaries), and sample short-buffer checks (`0`, `n - 1`,
or a prefix) on a subset of inputs. Exhaustive multi-capacity checks remain in the
unit and property suites. Decoding checks the first invalid byte index. Both the public decoder and all
`__internals` decode hooks take raw `&[u8]` directly without UTF-8 conversion, so
every backend sees raw non-UTF-8 bytes (including lone `0x80..=0xFF` bytes) as
well as valid Base58 and multi-byte UTF-8 invalid sequences. `encode_all` focuses
on encoding across all eligible encoders (`decode_all` covers decoding separately
up to 89,502 bytes).

The forced `radix` and `radix-portable` encoders bypass production CPU and size
selection, so differential checks exercise them on every target. Both fall back
to the division tree above the radix transform limit. Production dispatch depends
on the target, input size and utilization; see [DESIGN.md](../DESIGN.md#automatic-selection).
The `radix_boundaries` tests cover public dispatch and the 16 MiB boundary.

`check_all` (feature `check`) compares Base58Check encoding and decoding with
bs58, with and without a version byte selected from the input. It encodes the
input as a payload, then decodes that frame, the frame with one changed character,
the raw input and the input mapped to digits. Each case allocates exact-sized
output slices (with untouched-tail canaries on oversized buffers), runs one valid
conversion (exact or +17 slack), and samples short-buffer checks; capacity errors
may precede checksum errors only when the data does not fit. The oracle takes bs58's checksum
result and applies the version rule itself: bs58 0.5.1 compares the version with the
first checksum byte when the data is empty, while this crate reports a missing
version. Inputs are capped at 8,193 bytes for the quadratic oracle.
Valid frames are also decoded with a different expected version, including
missing-version data. Payloads of 28 and 60 bytes seed complete 32- and 64-byte frames.
It has deterministic payload seeds, a stored corpus, nightly mutation and merge
lanes, and ASan source-coverage and candidate replays with `check` enabled.

Radix seeds include binary powers and sparse values around leaf/tree boundaries,
so zero subtrees and sparse carry paths do not depend on random mutations.
`zero-run-*` seeds are `encode_all` inputs whose text contains 2,000–30,000-digit
runs of `1`, so that zero leaves and subtrees of the division tree are covered from
the start.

`mul_all` fuzzes bigint multiplication and NTT arithmetic directly on two
arbitrary little-endian `u64` limb slices up to 16,384 raw bytes (2,048 total
limbs), comparing `mul_with` (schoolbook, Karatsuba, unbalanced `mul_blocks`,
and native AVX-512 IFMA), `ntt_mul` (owned/cached, SIMD/portable,
prepared/unprepared, squaring, and capped-`max_log` recursive `split`), and
`ntt_mul_wrapped` (`mul_wrapped` / `mul_power_wrapped` modulo `2^(64 L) - 1`)
against `malachite_nz::Natural` with exact garbage-filled scratch buffers.

`encode_full_width` expands `&raw[1..]` to 256 KiB or 1 MiB of significant
bytes, selected by `raw[0]` bit 7, sets the first significant byte's high bit, and
prepends 1,024 leading zero bytes when bit 5 is set. Bits 0..5 select one backend
from the seven $O(n \log n)$ encoders eligible at that width (`auto`, `ntt`,
`ntt-cached`, `radix`, `radix-portable`, `ntt-portable`, `malachite`) and check it
against Malachite's independent integer conversion and the residue check, with
an exact/oversized buffer and occasional short-buffer checks. Every callback
performs a full conversion; 256 KiB exceeds native IFMA NTT thresholds and 1 MiB
reaches owned `log19` twiddles above `CACHE_MAX_LOG = 18` for both radix and
division-tree NTT encoders. The `full-width` feature enables it; the optional
manual Verification fuzz dispatch runs 180-second careful ASan campaigns for
default/cache and requires actual mutations. This structured input domain does not
cover every value at either width.

The two full-width targets share a deterministic expander where `raw[0]` is a
dedicated control byte and `&raw[1..]` is the payload seed, so mutating payload
bytes stays on the same width, mode and backend. With bit 6 clear, the payload
pattern repeats (defaulting to `0xA5` when empty). With bit 6 set, the payload
seeds a SplitMix64 stream and overlays the start of the output. Both modes remain
in the seeds. This adds nonperiodic large values; it does not add entropy to the
seed or cover every value at the expanded width. Because periodic/SplitMix64
expansion prevents compare-tracing hooks inside large arithmetic loops from
guiding raw-byte mutations, both full-width targets run with `--no-trace-compares`
and without `-use_value_profile=1`, keeping libFuzzer's 8-bit edge counters, ASan,
debug assertions and overflow checks.

`decode_full_width` maps the expansion to valid Base58 at 128 KiB or 2 MiB of
text, selected by `raw[0]` bit 7. Bit 5 adds a quarter-width run of leading `1`s;
the remaining suffix starts with `z`, so shrinking cannot avoid a large conversion.
Bits 0..5 select one backend from the decoders eligible at that significant length
(`auto`, `ntt`, `ntt-cached`, `ntt-portable`, `malachite`), comparing it with
Malachite's independent conversion and the residue check using one full conversion
and sampled short-buffer checks. It then inserts a raw invalid byte (`0x00`, `b'0'`,
`0x80`, or `0xFF`) and checks the selected decoder's first-invalid offset. These
targets use the `full-width` feature and an 8,193-byte raw mutation cap.

`encode_all` accepts up to 65,537 bytes: one byte past 64 KiB. Full-width inputs
cross from 8,192 to 8,193 `u64` limbs. `decode_all` derives its raw-input budget from
`max_encoded_len(65_537)`, currently 89,502 bytes. It checks raw bytes directly on
every eligible decoder (without UTF-8 validation or lossy rewriting), maps invalid
inputs to the alphabet to exercise full conversions, and inserts a raw invalid
byte or multi-byte UTF-8 sequence (adding 1–4 bytes) to check byte offsets.
The target also checks `into_array` at capacities 0, 1, 32 and 64, using bounded
129-byte raw and mapped prefixes. It checks output bytes, exact length errors,
short buffers and invalid-byte offsets with the documented error precedence.

The generator includes all-`z` inputs at 89,499..89,502 characters. Such an input represents
`58^n - 1`: 89,499 characters fit 8,192 limbs, while 89,500 require 8,193. The final
89,502-character seed can decode to 65,538 bytes, so the decode budget does not
impose the encode target's binary-length limit.

These budgets reach divide-and-conquer, matrix and NTT paths, including
the larger IFMA multiplication thresholds on supported CPUs. They do not cover
all supported NTT sizes or force unsupported instructions. For nonzero valid
inputs near either decode cap, the current split/power bounds prepare log14
tables; moving the cap does not cross that boundary. The next prepared-table
transition is at 96,641 characters. Actual transform use also depends on operand
lengths and the selected multiplication thresholds.

Install `cargo-fuzz` 0.13.2 and the nightly in
[ci/nightly/rust-toolchain.toml](../ci/nightly/rust-toolchain.toml) with `rust-src`.
Use a C++ compiler compatible with that toolchain's LLVM runtime. Run from the
repository:

```sh
nightly=$(sed -n 's/^channel = "\(.*\)"$/\1/p' ci/nightly/rust-toolchain.toml)
python3 fuzz/test_seed_corpus.py
python3 fuzz/seed_corpus.py
cargo +"$nightly" fuzz run --careful --sanitizer address encode_all fuzz/corpus/encode_small -- -max_len=2048 -max_total_time=60 -timeout=120 -rss_limit_mb=4096
cargo +"$nightly" fuzz run --careful --sanitizer address decode_all fuzz/corpus/decode_small -- -max_len=2048 -max_total_time=60 -timeout=120 -rss_limit_mb=4096
cargo +"$nightly" fuzz run --careful --sanitizer address encode_all -- -runs=0 -max_len=65537 -timeout=120 -rss_limit_mb=4096
cargo +"$nightly" fuzz run --careful --sanitizer address decode_all -- -runs=0 -max_len=89502 -timeout=120 -rss_limit_mb=4096
```

Linux CI installs `clang-23` and `libclang-rt-23-dev` from the signed
`apt.llvm.org` LLVM 23 repository. The package revision may advance within LLVM
23, but the compiler major remains matched to Rust's LLVM runtime.

### Constant-time API

Enable the fuzz crate's `constant-time` feature. The `ct_fixed` target
checks both fixed widths against bs58. Each input supplies binary bytes
and raw text. Short fields are left padded and byte 45 or 89, if present,
supplies an independent canonical length. The oracle drops leading zeros
only for numeric decoding. Validity is explicitly exposed in the harness.

Run from the repository root with the pinned nightly and cargo-fuzz.
These targets are outside the shared corpus store. The ISA smoke job
replays fixed seeds under both x86 ceilings with cache off. Sustained
mutation campaigns are separate from these correctness checks.

```sh
cargo +"$nightly" fuzz run --sanitizer address --features constant-time ct_fixed -- -max_len=89 -max_total_time=60
```

### x86 ISA ceilings

`FASTER_BASE58_FUZZ_MAX_ISA=host|avx2|sse41` selects a ceiling at **build time**
for `cargo fuzz`. The default, `host`, uses normal OS-aware runtime detection.
`avx2` disables AVX-512F, IFMA and VBMI dispatch. `sse41` also disables AVX2.
Allowed features still require actual hardware support. Each target validates
the requested mode and prints its effective features before any codec or custom
mutator can initialize a cache. An unsupported requested ISA fails startup.

Build and run each mode in a separate process. Cargo tracks this build setting;
changing it rebuilds the crate. The examples use separate target directories to
retain each binary. Sequential builds may share a target directory to reuse
dependencies. Use generic compiler flags for capped builds; globally enabled
AVX-512, or AVX for `sse41`, is rejected.
For example, on an AVX-512 host:

```sh
FASTER_BASE58_FUZZ_MAX_ISA=host RUSTFLAGS='-C target-cpu=generic' cargo +"$nightly" fuzz run --target-dir target/fuzz-host --sanitizer address encode_all -- -runs=0
FASTER_BASE58_FUZZ_MAX_ISA=avx2 RUSTFLAGS='-C target-cpu=generic' cargo +"$nightly" fuzz run --target-dir target/fuzz-avx2 --sanitizer address encode_all -- -runs=0
FASTER_BASE58_FUZZ_MAX_ISA=sse41 RUSTFLAGS='-C target-cpu=generic' cargo +"$nightly" fuzz run --target-dir target/fuzz-sse41 --sanitizer address encode_all -- -runs=0
```

Repeat for the other five targets and both cache policies. These ceilings select
crate dispatch paths; they do not emulate another microarchitecture. The setting
and diagnostic hook exist only under `cfg(fuzzing)`. Ordinary consumer builds
retain their normal feature detection and have no ceiling checks or state.

The corpus workflow adds one `isa_smoke` job on pull requests and its other
triggers. [smoke-isa.sh](smoke-isa.sh) replays 32 named inputs through `encode_all`,
`decode_all`, `mul_all` and `check_all` under both ceilings and both cache policies,
plus the [CT replays](#constant-time-api) with cache off. Cases cover empty/zero inputs, fixed widths and a split-carry
fallback, Matrix sizes, large inputs through 65,537 bytes, array decoding,
malformed text, and Base58Check. It uses ASan and debug assertions, disables compare
tracing, and verifies each binary's ceiling receipt. A mismatch or unsupported
requested ISA fails. It shares a build directory across builds.

Run the same check from the repository root on an x86-64 host with AVX2:

```sh
bash fuzz/smoke-isa.sh "$nightly"
```

The smoke passes individual seed files to libFuzzer, which executes each once.
It loads no stored corpus, performs no mutations, and uploads no coverage.
The full-corpus coverage and nightly mutation rows retain host dispatch. Sustained
capped campaigns remain manual. A hosted x86 job can select AVX2 or AVX-512
depending on its runner; a host row does not guarantee either ISA. When retaining
inputs from capped campaigns, preserve the union of each mode's minimization results.

### Padded CT tree campaign

The `ct_tree` target compares padded numeric encoding, raw decoding and
round trips. It caps input at 1,024 bytes to bound allocation and quadratic
oracle cost. Include lengths around 29, 40, 58, 80 and 928 in local seeds.

```sh
cargo +"$nightly" fuzz run --sanitizer address --features constant-time ct_tree -- -max_len=1024 -max_total_time=60
```

### Campaigns and corpora

`--careful` rebuilds the standard library with extra initialization and UB checks;
debug assertions and integer overflow checks remain enabled. Repeat with
`--features cache`; use `--sanitizer leak` for the separate LeakSanitizer campaign.
The short-input campaigns perform mutations quickly; replaying
the full boundary corpus exercises larger kernels without spending the entire
mutation budget on large inputs. For sustained large-input fuzzing,
replace `-runs=0` with `-max_total_time=3600`.

`encode_full_width` and `decode_full_width` add structured large-input mutations
(256 KiB / 1 MiB for encoding and 128 KiB / 2 MiB for decoding, with `raw[0]` as
a dedicated control byte and `&raw[1..]` as the payload seed). Shrinking raw
inputs cannot avoid native IFMA NTT thresholds or owned `log19`+ twiddles above
`CACHE_MAX_LOG = 18`. Unsupported CPU instructions are never forced. Threshold
retuning must recheck the size needed to reach actual transforms.

The fuzz-only `full-width` feature enables these slower targets. The optional manual
Verification fuzz dispatch runs them for 180 seconds with careful ASan in default/cache rows; general
targets and complete boundary replays remain separate. The raw mutation cap is
8,193 bytes. `-print_corpus_stats=1` supplies each base input's
`InputInfo::NumExecutedMutations` from libFuzzer bundled in `libfuzzer-sys`
0.4.13; its sum counts
post-initialization mutation attempts. It excludes corpus initialization and
leak-check repeats, and does not count distinct inputs. `check_mutations.py`
requires a nonzero sum and retains callback counts separately. Campaign logs,
statistics and corpora are uploaded with the existing fuzz artifacts.

The generator preserves existing seeds and fails if a named seed was edited,
including under `python3 -O`. Coverage seeds and crash artifacts are ignored by
Git. Replay any crash with
`cargo +"$nightly" fuzz run --careful TARGET PATH_TO_ARTIFACT`.

`base58.dict` is versioned on `main` and is passed to the mutating decode lane.
It supplies invalid ASCII and UTF-8 boundaries; structured 64-byte
`split-fallback-*` seeds force the correlated base-58^4 condition that makes
the fixed encoder's split carry use its serial fallback. These inputs belong in
the deterministic generator because the relationship is arithmetic, not a
useful byte token for a dictionary.

`encode_all` has a custom mutator. It occasionally builds such a split-carry
input (1 in 32 mutations, or 1 in 8 for inputs up to 128 bytes), and two in
eight, for inputs of 256..=65,537 bytes, mutate the input's base-58 digits via
the uninstrumented Malachite reference oracle rather than bytes: they write a run
of up to 20,480 zero digits, or apply libFuzzer's mutations to the digit values,
and decode the result back to bytes.
A changed byte rewrites every digit below it, so byte mutations almost never make
the zero-digit runs that zero whole leaves and subtrees of the division tree. The
other calls use libFuzzer's mutations. Replay, merge and coverage do not run the
mutator; the corpus keeps its byte results.

The shared corpus lives on the protected orphan `fuzz-corpus` branch. PR CI
replays a pinned revision. Manual Verification campaigns never publish; nightly
workers sample at most 16 stored inputs per general target (4 per full-width
target) and must report actual mutations.
The trusted publisher adds coverage-producing inputs after ASan replay and keeps
every stored input. See [corpus storage and publishing](../docs/fuzzing-corpus.md).
Run `python3 fuzz/corpus_store.py validate CORPUS_ROOT` before replay.

Initialization consumes `max_total_time`, but libFuzzer checks that limit only
afterward. Full-store replays and merges remain separate from mutation sampling.

To shrink the store, merge it with any new campaigns from the seeds alone, as in
[CI.md](../CI.md#fuzz-corpus-workflow), in every build that selects different code:
`-C target-cpu=generic` and `native`, cache off and on (`full-width` for the two
full-width targets and `check` for `check_all`), on AArch64 and on an x86-64 CPU
with AVX-512 IFMA and VBMI. Include the `avx2` and `sse41` ceilings with generic
flags and both cache policies on x86-64.
Store the union of the results only after an ASan replay of it on the same hosts.

See [CORRECTNESS.md](../CORRECTNESS.md) for run counts, sanitizer limits,
proof domains and missing Miri shims. PR CI replays the targets; the optional
Verification dispatch builds, mutates, and retains corpus/crash artifacts for 14 days.
