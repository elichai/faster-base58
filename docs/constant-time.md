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
u64 limbs, 10-digit chunks, and aggregate overflow and character validity.
Invalid digits are mapped to zero. A prefix that overflows can never become
in-range by appending nonnegative digits, even if the truncated accumulator
subsequently wraps. The padding-aware decoder checks the canonical length
against leading zero bytes plus significant Base58 digits.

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
- Follow-ups: fixed inverse matrix decoder using existing register SIMD
  parsers/panel kernels (mask invalid groups before multiplying), independent
  generate/propagate correction optimization, forced-backend tests, Kani
  carry lemmas, and dedicated benchmark/timing infrastructure.

The checked-in lockfile entries use registry checksums from the upstream
RustCrypto elliptic-curves lockfile; Cargo must confirm the resolution.
