# Experimental constant-time conversions

The optional `constant-time` feature uses RustCrypto's `ctutils` (Choice,
CtOption) without requiring std or alloc. These routines are candidates for
constant-time review, not an audited guarantee. Use numeric fixed-width Base58
for fixed-sized secrets; canonical length must be explicitly declassified when
ordinary Bitcoin Base58 interoperability is required.

## Arithmetic and implementation

The existing fixed matrix tables, limb extraction and SIMD column/digit kernels
are reused. All sizes and CPU feature branches are public. The scalar digit
mapping uses arithmetic rather than CHAR_PAIRS. For W <= 16 and B = 58^4,
A = W*(2^32-1), each column is at most A*(B-1) and carry at most A.
Thus the sum fits in u64. Segment carry correction always processes the entire
segment: its incoming carry is less than B^2, after one division it is less than
B, and after the next correction it is at most one. The final result equals
ordinary serial normalization. For 64 bytes the four segment boundaries are
0, 5, 11, 16, 22. There is no input-dependent fallback. The decoder uses fixed
u64 limbs and eight-digit chunks. The portable parser compares eight
lanes in a word. AVX2, NEON and Wasm SIMD128 reuse the matrix
parser without its early error return. The SSE4.1 parser shares the AVX2
nibble classes and uses 128-bit shuffles. A partial group is padded on the left with ASCII ones.
Invalid lanes have bounded but unspecified values. The validity flag
rejects the whole result. A prefix that overflows can never become
in-range by appending nonnegative digits, even if the truncated accumulator
subsequently wraps. The padding-aware decoder checks the canonical length
against leading zero bytes plus significant Base58 digits.

### Fixed-width backend selection

| Public capability | Encode 32 | Encode 64 | Decode 44 or 88 characters |
|---|---|---|---|
| Portable | scalar | scalar | packed scalar |
| x86-64 SSE4.1 | scalar | scalar | 16-byte SSSE3 shuffles and SSE4.1 test |
| x86-64 AVX2 | AVX2 | AVX2 | 32-byte AVX2 shuffles |
| x86-64 AVX2 + AVX-512F/BW/VL/VBMI | AVX2 | VBMI | AVX2 or opt-in VBMI |
| Little-endian AArch64 NEON | NEON | NEON | 16-byte register tables |
| Wasm SIMD128 | scalar | SIMD128 | 16-byte swizzles |

With `RUSTFLAGS="--cfg vbmi_decode"` the existing VBMI check also
selects the 64-byte matrix parser for numeric decode and its callers.
The short head writes one or two 32-byte panels. Its mask depends only
on the public character count. All payload lookups stay in registers.
The generic build retains AVX2 as the highest decoder tier.

The x86 32-byte numeric encoder uses AVX2 column sums and a single
fixed carry chain. The top group has five zero columns. Its first 20
characters are discarded at a fixed offset, and the final store starts
at byte 12 of the 44-byte result. Ordinary 32-byte encoding stays scalar.

x86 uses the existing runtime feature checks in descending order.
SSSE3 alone and SSE4.2 have no separate dispatch. AVX-512F alone does
not select VBMI. NEON and SIMD128 are compile-time choices. The parsers
write full blocks even on error. For at most 88 characters, the 24-group
scratch array covers either six 16-byte blocks or three 32-byte blocks.
A shorter head is copied using its public length. Secret indices select
lanes inside registers. Instruction timing, Wasm engine lowering and
the target's data-independent timing configuration require separate review.

Wasm fixed encoding uses the high half of a reciprocal product and a
single masked correction for carry and scalar digit extraction. For
divisor D and M = 2^64, floor((M−1)/D) differs from M/D by at most
one. Multiplying by an input below M and dividing by M leaves an error
below one. Review the emitted multiply helper and engine code as well
as the absence of integer division on payloads.

## Verification before claiming constant-time

- cargo test --locked --no-default-features --features constant-time --test constant_time
- cargo test --locked --features constant-time --lib ct::tests
- Repeat in release, with overflow checks enabled, with generic and native CPU
  features; run on x86-64 AVX2/VBMI and AArch64 NEON, and force each backend in
  dedicated tests. Compare normal API benchmarks to ensure no regressions.
- Inspect linked optimized code, including ctutils/cmov, with llvm-objdump.
  Check dataflow into conditional jumps, memory addresses, panics, variable
  latency instructions and compiler-generated division helpers; public loops
  and CPU dispatch are allowed. Inspect callers after fat/thin LTO as well.
- Use ctgrind on supported instructions (mark input undefined until output
  and validity are revealed). Use dudect on physical machines, with warmed
  public dispatch and randomized classes: zero/random, all leading-zero
  counts, known segmented carry fallback inputs, invalid-first/invalid-last,
  valid/invalid and overflow/in-range. Include the old encoder as a positive
  control. A null statistical result does not establish constant time.
- ARM DIT / Intel DOIT and the wider microarchitectural threat model must be
  considered. Wasm JITs and 32-bit compiler runtime helpers are not audited.
- Follow-ups: fixed inverse matrix accumulation with bounded invalid groups, independent
  generate/propagate correction optimization, forced-backend tests, Kani
  carry lemmas, and dedicated benchmarks and stronger statistical timing infrastructure.

## Reproducible smoke timing and assembly entry points

```sh
cargo run --locked --release --no-default-features --features constant-time --example ct_audit -- 1000000
llvm-objdump -d --demangle target/release/examples/ct_audit
```

The example randomizes measurement order, excludes generation and dispatch
warmup from timing, reports Welch's t-statistic for each pair, and includes
the ordinary canonical encoder as a positive control. Named non-inlined
`audit_encode_32`, `audit_encode_64`, `audit_decode_32`, `audit_decode_64`
entry points aid linked-binary inspection. The harness is deliberately a
smoke test: use dudect, multiple physical targets and the targeted segment
fallback corpus before making claims. No CI timing threshold is asserted.

Independent BigInt arithmetic-model checks during authoring: 1,515 32-byte
and 2,027 64-byte encode/roundtrip cases (including binary power boundaries),
plus 2,000 random full-width alphabet strings at each size checked against
exact integer decoding and overflow. This is not execution of the Rust code.

## Shared code and linked size

Avoid generic CT parameters on the whole NTT engine, transform kernels, table
objects, planner and recursion solely for policy selection. A policy selected
by the API is public and may branch at phase boundaries, never on input data.
Keep small add/borrow or alphabet kernels specialized when that preserves the
fast path. Share the wrapped NTT orchestration and radix CRT/carry pipeline;
choose the correction only after the common work. Coefficient callbacks are
still generic to preserve inlining and arithmetic fusion, not multiplied by a
CT type parameter. No-inline boundaries are intentional in benchmark builds;
LTO may still clone code, so inspect the linked output rather than assuming
source reuse implies machine-code reuse. Revisit the boundaries when CT NTT
is exposed outside __internals.

Measure both APIs together, not just either API in isolation. For the NTT
multiplication fixture run:

```sh
for mode in fast fixed both; do
  CT_SIZE_MODE="$mode" cargo build --locked --release --features __internals --example ct_ntt_size
  size -A target/release/examples/ct_ntt_size
  stat -c %s target/release/examples/ct_ntt_size
done
```

Use the same Rust compiler, CPU flags, features and LTO setting for all modes.
Compare the combined .text/.rodata against the larger single-mode fixture and
compare the fast-mode build and paired timing benchmark against the prior
implementation. The fixture does not measure whole Base58 or the feature-off
public API. A small size delta is not a security proof. Public mode dispatch
must be checked alongside secret-dependent branches and memory accesses.

## Internal multiplication experiments

The wrapped multiplier treats operand lengths, transform shape, backend,
preparation state and policy as public. Its fixed-work fold scans the whole
destination twice per block. After an overflow the wrapped sum is at most
2^(64L) − 2, so adding the overflow bit cannot overflow again. The final
CRT carry uses the same rule. Neither the ordinary dispatcher nor the
general Base58 API inherits a timing guarantee from these experiments.

Radix correction sends each quarter's independent carry plus its correction
carry into the next quarter. Two divisions suffice to reduce any admissible
incoming carry below B = 58^5. Each remaining digit needs one conditional
subtraction because both operands are below B. The Kani harness
`ct_radix_digit` checks this last step. The caller must guarantee the full
sum fits, including the low addend.

## Padded numeric trees

The internal `encode_ct_ntt` and `decode_ct_ntt` probes require both
`constant-time` and `__internals` (hence allocation). They use the Bitcoin
alphabet with numeric padding. Encoding returns 40 characters per started
29-byte block. Decoding accepts arbitrary text lengths and returns 32 bytes
per started 40-character block, including high zero padding. Empty inputs
give empty outputs. The caller knows the original width separately.

Each probe supports at most 2^20 blocks. Only a public size failure gives
`None`. Invalid blocks contribute zero and clear the decoder's
`Choice`. Discard invalid results and explicitly check any excess high
bytes before narrowing into a smaller type. These are experimental hooks,
unsuitable for secrets pending target-specific review.

Lengths, buffer alignment, dispatch, cache state, transform plans and scale
powers are public. Payloads, leading zeros, digits, carries and validity
are secret. [The tree invariants](../DESIGN.md#internal-fixed-work-conversion-trees)
justify full-width products without trimming. The shared SIMD kernels,
allocation behavior, release code generation and instruction timing still
require review. Debug checks, zeroization and side channels outside the
branch/address model are outside the contract.


## Linked checks and taint boundary

Run `python3 scripts/check_ct.py --memcheck` on x86-64 Linux with GNU
objdump, a C compiler, Valgrind and its headers. Without the flag the
script only builds and inspects code. It uses the pinned rustc, a locked
no-default-feature CT build, generic release, opt-level 3, fat LTO and
16 consumer codegen units. The second build uses the existing fuzz ISA
ceiling to exclude AVX2 and VBMI and exercise SSE4.1 where available. Inspect both .asm files in
`target/ct-review` after compiler changes.

The consumer directly repeats ordinary Rust calls to the numeric APIs
and padded wrappers. Its count and addresses are public. Review conditional
edges, memory operands and helpers back to their sources. Public lengths,
CPU tests, table row numbers and repeat counters are allowed. An instruction
inventory cannot tell whether a register holds a secret or find every
indirect callee. New divide, square root, gather or bit extraction/deposit
instructions require review even if their operands turn out to be public.
Register shuffles are distinct from indexed memory loads.

The C driver marks payloads undefined, including the claimed canonical
length derived from them. It never observes decoded bytes, prefix count or
validity. Only the test fixture is marked defined after the calls. Memcheck
can flag executed conditional jumps or addresses derived from these bytes.
It cannot establish instruction latency or cover unexecuted paths. The
separate timing example exercises valid, overflow and invalid-position
classes. Inspect the positive control and repeat on quiet hardware.

Portable validity and overflow use a single OR reduction before conversion
to Choice. Each SIMD parser converts its aggregate test once and combines it with
overflow. Prefix equality is cumulative, since a mismatch must disable
every subsequent contribution. Revealing a canonical suffix or returning
an ordinary first-error index is a separate declassification decision.
Sharing a parser does not give the ordinary API a timing guarantee.
