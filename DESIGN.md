# Algorithms and resource costs

The public API uses `Base58`. Default feature `alloc` selects fast
allocating backends; disabling it selects heap-free conversion. Named backends,
portable controls and tuning hooks require `__internals` and are unstable.
The library uses `core` and `alloc` by default. `cache` enables `alloc` and `std` and retains
generated tables. See [correctness and verification](CORRECTNESS.md),
[measurements](docs/performance.md), and [implementation references](REFERENCES.md).

Automatic backend policy lives in `src/api.rs`. Its encode/decode selectors are
shared by plain and checked buffer calls. Fixed-size encoding and tiny decoding
run before general selection; their wrappers preserve the specialized input
contracts.

Decoders take raw bytes and return a crate-private two-variant error; only the
public terminal methods convert it to `Error`. Kernels that can fail only on
capacity return the zero-sized `BufferTooSmall`. This keeps hot-loop result
layouts independent of public, feature-gated error variants. Encoder output is
alphabet bytes only, so `.onto()` and `.into_string()` skip UTF-8 validation
(a debug assertion checks it).

Base58Check uses the same conversion families; input loading and final
serialization sit outside the arithmetic bodies, so checking adds no arithmetic
monomorphization. Encoding feeds small frames as borrowed segments and stages
larger frames inside the output. Checked decoding writes two logical segments,
the data in the caller's buffer and the four-byte checksum on the stack, and
verifies the checksum after conversion, before the version.

## Conversion families

| Family | Method and role | Main cost |
| --- | --- | --- |
| Batched | Horner conversion, seven binary bytes or ten Base58 digits per step; paired updates overlap carry chains | Quadratic work, no heap allocation |
| Karatsuba | Balanced radix conversion with Karatsuba multiplication and batched leaves | Per-call powers, reciprocals and scratch |
| Matrix | Independent multiply-adds against a power table, followed by bounded carry passes | Quadratic table size and work; setup can dominate small calls |
| NTT | Balanced radix conversion with transform multiplication and prepared powers | Subquadratic large-input work, substantial scratch and twiddle storage |
| Malachite | Development-only multiplier adapter and separate radix oracle | Not a normal dependency; its multiplier shares our conversion tree |

Integers use little-endian `u64` limbs. A radix chunk is `58^10`. Powers omit low
zero limbs using `58^k = 2^k * 29^k`, reducing multiplication work.

[Batched decoding](src/batched.rs) keeps its top limb separate so an exactly
sized output buffer suffices. [Encoding](src/encode/batched.rs) stores temporary
limbs inside the eventual output and uses reciprocal splitting by `58^10`.
Each ten-character chunk is formatted as five two-character pairs, reusing the
two-character lookup table to avoid dividing by 58 for each digit.
The public paths handle empty and tiny inputs before the general loops.

[Divide-and-conquer decoding](src/dc.rs) combines `high * (58^10)^e + low`.
[Encoding](src/encode/dc.rs) divides by the same powers, then emits quotient and
padded remainder recursively. Barrett estimates use reciprocals refined by Newton
steps; each power and reciprocal is reused within one conversion. Karatsuba
and the fallback NTT encoder share this conversion tree. Unbalanced products
use blocks. Decoding leaves hold at most 256 chunks, 128 on Wasm and 64 on x86
with IFMA Karatsuba products, which are cheap relative to the quadratic leaves.
The tree needs at least two leaves.

Without `cache`, the public encoder uses a
[stack-only base-`58^4` multiplication tree](src/encode/stack.rs) for medium inputs
from 112 through 4096 significant bytes (3072 on scalar Wasm, 768 on Wasm with
`simd128`), allocating no heap storage. Fixed 64-byte leaves reuse the fixed-size
matrix column kernel (`columns_64`), a binary tree merges blocks up to 512 bytes using
compile-time powers `256^64` through `256^256`, and larger inputs fold 512-byte blocks
in place with `256^512` (1,316 bytes of compile-time power constants in total).
Products use uncarried `u64` polynomial Karatsuba down to a 44-digit schoolbook
basecase (with SIMD convolutions on little-endian AArch64 NEON, x86-64 AVX-512F and
AVX2), followed by a four-way interleaved carry pass. Two out-of-line stack frames keep
small encodes free
of stack probes (~3.1 KiB through 512 bytes, ~13.4 KiB for 513–4096 bytes). The
standalone Karatsuba division-tree encoder remains an internal comparison hook
(`__internals`); no-allocation builds (`!alloc`) keep batched encoding outside 32/64
bytes to preserve minimal stack and linked code size.

On little-endian AArch64 with NEON, on x86-64 with AVX2 or AVX-512F and on Wasm, large
encoding can instead use a
[multiplication tree in base `58^5`](src/ntt/radix.rs). It splits at byte
boundaries into leaves of up to 64 bytes and combines `hi * 256^k + lo`, avoiding
reciprocals and division at each node. Leaves reuse the fixed 64-byte base-`58^4`
matrix kernel (`columns_64`) and repack every 5 base-`58^4` columns (20 Base58
digits) into 4 base-`58^5` digits with independent 32-bit constant divisions. Three NTT
primes recover the digit products; the shared vectorized three-prime Garner kernel
(`Kernels::garner`) and one `u64` carry pass (splitting `q1 * q2` by `58^5` so no
`u128` division is needed) also add `lo`. Products use the same negacyclic/cyclic
[`Plan`](src/ntt/mod.rs) pieces as general NTT multiplication, keeping transform
utilization above 80% across non-power-of-two sizes and eliminating the power-of-two
padding cliffs. Powers and prepared transforms remain local to the conversion; each
prepared power stores the pieces of its own `Plan` (reused directly on matching plans,
by cyclic prefix on smaller cyclic pieces, or across piece plans when the stored plan
is cyclic). Eligible conversions borrow the existing shared three-prime tables under
`cache`; larger or uncached conversions build owned three-prime tables with
`Tables::new`. Recursive calls reuse one in-place digit buffer, holding the low child
in its lower half and the high child in its upper half until the multiply-add consumes
it. Power digits share one backing vector; lower prepared spectra share another. The
top power is transformed in arithmetic scratch when used at the root, so it needs no
stored spectrum. Seed bytes, power metadata and schoolbook tiles stay on the stack,
including for sparse, unbalanced products. All owners are dropped on return.
This route requires more than 3072 significant bytes (on AVX-512F, 27 KiB; on
AVX2 without AVX-512F, 16 KiB; on Wasm with `simd128`, 768) and a root transform
within `2^MAX_LOG` points (roughly 30 MiB of significant input). No separate
utilization-fraction fallback is needed because `Plan` eliminates heavy padding.
On Wasm the default encoder's NTT threshold equals the route's minimum, while native
builds enter NTT above 4096 significant bytes (after the stack-only medium encoder).
On Zen 5 the division tree with IFMA Karatsuba products is faster up to about 26 KiB.
Inputs above the transform limit, x86 CPUs without AVX2 or AVX-512F and other targets
keep the division tree. The carry pass runs four interleaved chains over quarters of
the digits, then adds each quarter's carry into the next.

[Matrix encoding](src/encode/matrix.rs) maps 32-bit words to base `58^4`;
[decoding](src/matrix/mod.rs) maps four-character groups to base `2^32`.
Eight-row, four-column panels share SIMD multiply-add kernels. Scheduled carry
passes and compile-time bounds keep accumulations within `u64`. NEON, Wasm SIMD128
and x86 AVX2 also parse in SIMD: they map and validate 16 or 32 characters, then
form `58 a + b` pairs and `58^2 p + q` groups with multiply-adds. The
largest pair, 3363, fits a signed 16-bit lane. AVX2 maps each byte through two
nibble-indexed class tables and one offset table, without a range compare per
alphabet segment. Validation only sets a flag; the scalar scan still reports the
first invalid byte. The first-invalid-byte scan is a shared cold error handler.
Batched decoding and Horner leaves keep their scalar ten-character chunk parse
on every target. Divide-and-conquer decoding validates the whole input before
allocation and arithmetic; its Horner leaves check that invariant only in debug
builds.

Fixed 32/64-byte encoders use the same matrix idea with compile-time tables and
local sums. Their table type keeps rows first and 16-byte aligned for NEON
column loads, avoiding sensitivity to incidental constant placement.
Fixed dimensions remove table construction and dimension handling;
64-byte kernels also segment the carry chain. Both allocation policies select these
specializations directly. The internal Matrix comparison hooks use the general
matrix kernel. Their short carry schedule needs fixed-size bounds and cannot
replace the general schedule directly. Nearby lengths are not padded into these
kernels, which would slow zero-heavy inputs, and there is no fixed-size decoder: the
general decoder is faster on M5.

[NTT multiplication](src/ntt/mod.rs) uses two 32-bit coefficients per limb,
three primes below `2^30`, Montgomery products and exact CRT reconstruction.
Forward transforms use Cooley-Tukey (CT, natural order to bit-reversed order)
and inverse transforms use Gentleman-Sande (GS, bit-reversed order to natural
order), avoiding a separate bit-reversal pass. Kernels pass values in `(-q, q)`.
Inside forward CT, values stay below `2 q`: every other stage reduces `x` before
each butterfly (and `y` in the `w = 1` block), and only the last stage (`h = 1`)
reduces its outputs ([`reduces_x`](src/ntt/portable.rs)). Inverse GS reduces
every butterfly sum and uses Montgomery products for multiplied differences,
keeping all values in `(-q, q)`. Both directions use L1 cache blocking
([`L1_BLOCK`](src/ntt/portable.rs) = `4096` `i32` elements, 16 KiB): forward CT
runs outer stages breadth-first across the array until sub-blocks fit in
`L1_BLOCK`, then finishes each chunk depth-first; inverse GS runs inner stages
depth-first per chunk before the outer breadth-first stages. Garner's CRT step
normalizes only the first residue. Squares and prepared radix powers save
transforms; cyclic/negacyclic pieces reduce padding. Negacyclic transforms
(`forward_nega` and `inverse_nega`) evaluate odd frequencies directly from
`zeta[1..n]` (extending cyclic's `zeta[..n/2]` through `zeta[n/2..n]` in a
`2n`-point table) without separate twist or untwist passes. Wrapped products
shorten some reciprocal work. The `2^23`-point transform cap supports the
coefficient bounds; larger products split. It is not an input limit.

### Fixed matrix bounds

Write the input as a sum of words `w[k] * 2^(32k)`, starting at the low end.
In the [fixed encoder](src/encode/matrix/fixed.rs), row `k` expands that power
in base `B = 58^4`. Exchanging the word and digit sums gives column
`t[j] = sum_k w[k] * rows[k][j]`. A carry replaces `t[j]` by its remainder
and adds its quotient to the next column, preserving the weighted sum.

`Table::check` uses the actual row digits and reserves `floor(u64::MAX / B)`
in every column for the incoming carry. The first carry is zero. Each
checked sum fits in `u64`, so dividing it by `B` gives at most the amount
reserved in the next column.
`tables_hold_the_powers` independently reconstructs each power and checks
where each [SIMD panel](src/encode/matrix/x86.rs) can start.

For a segment starting with column `t` and incoming carry `c`, the extra
carry into its second column is
`floor(((t mod B) + c) / B)`. If adding that to the second digit stays
below `B`, the segment's outgoing carry is unchanged. This is why
`carry_split` can accept all boundaries together when every check passes.
Otherwise it discards the result. The Kani harness
`fixed_split_carry_matches_serial` checks successful repairs for three
two-column segments under its input bounds. The unit test
`split_carry_matches_serial` also exercises the fallback condition.

### Radix coefficients and carries

The [radix encoder](src/ntt/radix.rs) uses `R = 58^5`. For operand lengths
`m` and `n` in radix digits, each ordinary convolution coefficient contains
at most `min(m, n)` products. Since `m + n <= 2^23`, the coefficient is at
most `2^22 * (R - 1)^2`, below the product of the [three primes](src/ntt/tables.rs).
This bound applies after recombining any cyclic and negacyclic pieces.
The addend enters later, outside the transform.

[Garner reconstruction](src/ntt/crt.rs) gives
`x = r1 + q1 * v2 + q1 * q2 * v3`. To extract a digit without dividing a
wide integer, write `q1 * q2 = R * h + l`. Then `ntt_finish` computes

```text
low        = r1 + q1 * v2 + l * v3 + incoming + addend_digit
digit      = low mod R
next_carry = floor(low / R) + h * v3
```

The first two terms together are below `q1 * q2`. With `v3 < q3` and
`incoming <= CARRY_BOUND`, the first compile-time check on `LOW_MAX`
ensures the low sum fits in `u64`. The second proves the same carry bound
for the next step. Each quarter starts with zero carry, so the omitted
contribution at each internal boundary is the preceding quarter's carry times
the place value there. Adding these contributions can ripple across
several quarters, as tested by
`quarter_carries_reach_nonzero_tails_and_cross_quarters` in the radix module.
See the [arithmetic references](REFERENCES.md#implementation-and-arithmetic-references)
for the matrix method and mixed-radix reconstruction.

## Automatic selection

Crossovers are tuning choices, not input limits. After the tiny and fixed routes,
Auto strips leading zeros once and selects by significant length in
[`src/api.rs`](src/api.rs). Selected kernels check their size preconditions and
do not dispatch again. Small inputs avoid large stack frames and multiplier
construction. Internal comparison wrappers accept every length to test fallbacks.

Leading zeros affect the selected backend and allocation behavior. With `cache`,
a short significant suffix can select Matrix even when the total input is large.
NTT entry points are outlined to keep large stack frames out of tiny encode calls.

| Mode | Encode | Decode |
| --- | --- | --- |
| Auto, default | Fixed matrices at exactly 32/64 bytes; batched below 112 significant bytes; stack-only base-`58^4` D&C from 112 through 4096 significant bytes (3072 on scalar Wasm, 768 on Wasm with SIMD128); then owned NTT | Tiny through two text bytes; batched through 5120 significant digits (7250 with NEON, 2560 on Wasm, 1280 with IFMA); Karatsuba through 5632 except on NEON and Wasm; then owned NTT |
| Auto + `cache` | Tiny/fixed routes first; batched below 52 significant bytes (40 on Wasm with SIMD128); general Matrix through 8192, or 3584 with IFMA; then NTT | Batched below 576 significant digits on NEON/Wasm, 1024 elsewhere; supported medium-size Matrix; then NTT |
| Without `alloc` | Fixed 32/64-byte matrices; batched elsewhere | Tiny/batched |

Cached decoding uses Matrix only on NEON, Wasm or x86 with SSE4.1. Its upper
boundary is 5632 significant digits, reduced to 5120 with IFMA. IFMA hosts compiled
with AVX2 use batched decoding from the minimum Matrix size through 5120, then
NTT above 5120. Targets without a supported Matrix kernel use batched decoding
through 5632, then NTT. Recursive leaves also have independent thresholds.

The short-leaf decode limits are four leaves (`2 * dc::min_digits()`): with two
leaves the tree lost to batched decoding on Zen 5 and under V8, with four it won.
On NEON the NTT decoder overtakes batched decoding before Karatsuba does.

`Ntt` builds owned tables lazily when a product needs transforms. Only
`cache` builds contain shared `OnceLock` stores; `__internals` does not enable them.

## Architecture-specific work

| Target | Selected operations | Source layout |
| --- | --- | --- |
| Little-endian AArch64 + NEON | Matrix parsing/panels and character packing; fixed encoders; NTT butterflies, pointwise products and CRT | `matrix/neon.rs`, `encode/matrix/neon.rs`, `ntt/neon.rs` |
| x86-64 SSE4.1 / AVX2 | Matrix panels; AVX2 Matrix parsing; AVX2 fixed 64-byte encoding; target-feature Rust NTT wrappers | `matrix/x86.rs`, `encode/matrix/x86.rs`, `ntt/x86.rs` |
| x86-64 AVX-512 | Native NTT; VBMI fixed 64-byte encoding; IFMA radix-`2^52` schoolbook leaves | `ntt/avx512.rs`, `encode/matrix/x86.rs`, `mul_ifma/avx512.rs` |
| Wasm with `simd128` | Matrix parsing/panels; fixed 64-byte column sums and characters; NTT butterflies, pointwise products and CRT | `matrix/wasm.rs`, `encode/matrix/wasm.rs`, `ntt/wasm.rs` |
| Scalar Wasm and other targets | Portable kernels; LLVM may vectorize them when the target permits it | Shared portable modules |

On x86, runtime checks guard the required ISA combinations. With `std`, detection
uses `std::is_x86_feature_detected!`; otherwise it uses `cpufeatures`. The latter
caches five atomic-byte detection results without heap allocation. Cargo still
resolves that x86 dependency with `std`, but those detector expansions are excluded.
Native x86 kernels also require baseline SSE2 in the target. Soft-float targets
without it use portable kernels; runtime CPUID cannot opt them into SIMD.
Selectors use `core::cfg_select!`; the MSRV is Rust 1.95. A Matrix conversion checks
for AVX2 once and runs its whole panel loop in one AVX2 function; without AVX2, each
panel selects the SSE4.1 or portable kernel.

SIMD applies beyond fixed lengths. Fixed 32-byte x86 encoding deliberately uses
plain Rust; fixed 64-byte encoding has explicit vector kernels. AVX2 NTT wrappers
allow LLVM vectorization, while AVX-512 kernels are hand-written. `*_portable`
hooks replace a kernel family, not every downstream fallback, and do not promise
scalar assembly. Wasm `+simd128` requires a SIMD-capable engine and has no scalar
runtime fallback within that module; its kernels are selected at compile time.
Wasm has no 32-bit high multiply, so they widen products with `extmul` and pick the
needed halves with one shuffle. Splat operands of those products are read through
`black_box` inside each loop: otherwise LLVM hoists their extension and emits
`i64x2.mul`, which V8 expands to several instructions. Fixed 32-byte encoding and
general Matrix character packing stay scalar on Wasm. Measurements show mixed
tradeoffs; see [performance](docs/performance.md).

Dispatch calls one `#[target_feature]` function per kernel. The vector code it runs
is inlined into it, or kept in functions that have those features themselves (cold
paths and kernels selected by pointer). Code on vectors therefore uses
`#[inline(always)]` functions and explicit arrays, not `core` array and iterator
adapters, nor closures outside `#[target_feature]` functions: those compile without
the caller's target features, so a copy that LLVM keeps out of line turns each
intrinsic into a call. CI checks every out-of-line crate function against
`scripts/check_simd_inlining.txt`
([CORRECTNESS.md](CORRECTNESS.md#tests-and-independent-references)).

The IFMA leaf threshold is a constant. Generic x86 builds read cached CPU
feature flags in the NTT short-product fallback.

## Heap, stack and cache costs

Internal heap consists of live conversion workspace and retained tables. Caller
input and output storage are separate. A warm call can make no new allocations
while its cached tables still occupy heap; the measured peak includes those tables.

Without `alloc`, conversion makes no allocator calls on cold, warm, success or error paths. Its
general-size conversion remains quadratic. Fixed tables have a combined
reference layout of 1968 bytes; emitted binary bytes can differ.
The default medium stack encoder adds 1316 bytes of compile-time power constants
(`256^64` through `256^512`) and uses out-of-line stack frames of about 3.1 KiB
(through 512 bytes) and 13.4 KiB (513–4096 bytes) with zero heap allocation.
`.into_array::<N>()` constructs an `N`-byte local result. General Matrix uses about
30 KiB encoder / 14 KiB decoder stack; recursive encoder leaves add about 8 KiB.
These are source estimates, not measured stack high-water marks.

Plain encoding `.into_vec()` / `.into_string()` strips leading zero bytes first,
reserves one byte per leading zero plus `max_encoded_len` of the significant suffix,
and truncates after conversion without reallocating; `Base58Check` owned encoding
continues to reserve `max_encoded_len(input.len())` for framing.
Decoding `.into_vec()` reserves one byte per leading `'1'`, then `d - d/4 - d/64` bytes
for the remaining `d` text bytes. The integer bound follows from `58^64 < 256^47`
and cannot overflow. It saves about 26.6% of output capacity for long significant
text; backend scratch is additional. The
prefix scan is shared with dispatch, and truncation does not reallocate. Tiny
inputs of at most two bytes retain the short route. Empty input returns before
entering the nonempty decoder. See [performance](docs/performance.md) for measured
owned-result and resource tradeoffs.

Matrix construction reuses eight scratch rows. One table has three allocations:
temporary rows, retained panel metadata and retained coefficients. Combining all
three into one retained owner would keep dead scratch alive. Final coefficient
counts are reserved once. Provably insufficient buffers are rejected before
table setup without requiring worst-case output capacity.

The divide-and-conquer decoder sizes limb buffers by `full_limbs` rather than chunk
count. Without prepared powers it packs result, powers and scratch into one arena;
when prepared powers are used, it packs Phase 1 (half-size child scratch and the
prepared power spectra) and Phase 2 (root output and root multiplication scratch)
into the front of one buffer alongside the power table and root halves, releasing
prepared powers before reusing the front for the root product.
Encoder divisors borrow one pre-sized payload for normalized powers and
reciprocals; original powers and their construction scratch share one buffer, reused
for the root division and dropped together with the input limbs before child prepared
transforms and child conversion scratch are allocated. Prepared NTT operands either
use the caller-owned decoder arena or share one pre-reserved vector (`power_data`)
containing all three prime transforms per power; decoding squares each prepared
power from those transforms, without a forward transform.
Skipped prepared powers do not grow metadata, but still clear an existing slot.
Karatsuba scratch is `5*n + 64` limbs. Within the transform domain, NTT scratch
uses the workspace of `Plan::new(2*n)` (which grows monotonically across cyclic,
one-piece and two-piece plans because `pieces()` carves `sums` buffers only when
an operand can exceed 8 cyclic blocks), plus 128 spare limbs and clipped at
`12*n + 128`.
After preparation it is also capped using the maximum supported transform length:
direct products fit the envelope at that limit, while larger products split and
use a temporary plus the ordinary envelope of their half-sized children. For
`cap = 2^(log - 2)`, operands through `cap` use the ordinary envelope. Larger
operands use `max(8*cap + 128, n + 1 + ordinary(ceil(n/2)), 5*n + 64)`. This
evaluates the ordinary envelope once and includes Karatsuba explicitly for
`n >> cap`. Transforms split above the prepared `log` even when borrowing a larger
cached table, so cached and owned requests share the same prepared cap. Both bounds
cover Karatsuba and preserve
the DC, block and split inequalities.
These are operand bounds in `u64` limbs, not total conversion memory.

The base-`58^5` radix encoder batches prepared spectra and child workspace in one
`i32` arena. Each level's `Plan` has nondecreasing `width()` and `max_piece()`,
so a child or power-building square needs `3 * width + max_piece` elements and
the root needs `3 * root_width + root_max_piece`. With `S` total spectrum
elements across levels `0..levels - 1` above `THRESHOLD`, the arena holds
`max(S + 3 * child_width + child_max_piece, 3 * root_width + root_max_piece)`
elements. After both root children finish, the stack-held power metadata and its
spectrum borrows end, and the entire arena serves the root's residues and temporary
piece buffer. This never increases the arena payload, including small inputs with
no spectra.

| Retained with `cache` | Heap payload capacities | Static headers, 64-bit layout |
| --- | ---: | ---: |
| All five encoder + four decoder Matrix classes | 18,617,760 bytes | 504 bytes |
| Production NTT logs 5–18 | 983,016 bytes | 1216 bytes |
| Combined maximum after using every production class | **19,600,776 bytes (18.7 MiB)** | **1720 bytes** |

These stores are absent by default. Initialized classes remain for the process
lifetime, and history affects reuse. The largest Matrix tables retain 11,510,016
encoder / 2,437,248 decoder bytes. NTT log `l` logically represents `2^(l - 1)`
bit-reversed balanced Montgomery `i32` roots `zeta[0..2^(l - 1)]` per prime across
all three primes (`n/2` entries for an `n`-point transform). Because
`bitrev((hi << 14) + lo) = bitrev(hi << 14) + bitrev(lo)`, [`Twiddles`](src/ntt/tables.rs)
factors entries at `FACTOR_SHIFT = 14` (`2^14 = 16,384`) into one boxed slice per
prime: `lo` holds `zeta[0..min(2^(l - 1), 2^14)]` and, when `l > 15`, `hi` holds
`zeta[h << 14]` for `0 <= h < 2^(l - 15)`. Each prime stores
`Twiddles::storage_len_for(l)` elements, so log `l` needs `6 * 2^l` bytes for
`l <= 15` and `12 * (2^14 + 2^(l - 15))` bytes for `l > 15` (at most 199,680 bytes,
or 195 KiB, at `MAX_LOG = 23`). Both `lo` and `hi` are independent of `l`, so every
smaller table is an exact prefix of a larger one. Outer stages above `L1_BLOCK` and
transforms needing at most `2^14` roots read `lo` directly; larger transforms
materialize each out-of-range `L1_BLOCK` chunk's roots into a 16 KiB stack buffer
from `lo` and `hi`. Inverse transforms reuse the same `zeta` table without a separate
inverse table: on each dyadic interval `[m, 2m)`,
`zeta[m + j]^-1 = -zeta[2m - 1 - j]`, and the GS butterfly absorbs the negation
in `(v - u) * zeta[inv_idx(b)]`. Negacyclic transforms of length `n` read
`zeta[1..n]` (including `zeta[n/2..n]` at the final stage) from a `2n`-point
table, with no separate twist or untwist pass. Montgomery companions are derived
with a wrapping 32-bit multiply when loaded, including SIMD loads. Logs above 18
remain owned even with `cache`. The internal cache helper also accepts logs 1–4;
filling those would raise its NTT bound to 983,196 bytes.

Retained capacities exclude allocator overhead, construction scratch, prepared
powers, stack and concurrent conversions. Both the division-tree and radix
routes can require 197,376 bytes (192.75 KiB) of owned three-prime twiddles
(`log = 21`) for a 4 MiB significant encode. The selected AArch64, x86 and Wasm
radix route packs five Base58 digits per `u32`, pools its in-place digit and
prepared-spectrum scratch, avoids Matrix leaf caches, and retains nothing itself
under either cache policy. The
[performance guide](docs/performance.md#cache-and-memory) explains how to measure
requested-layout peaks separately from timing and gives measured internal heap
by payload size, including first-call setup and retained tables. Caller input and
output storage are separate costs.

Precomputing every general cache table would embed roughly 18.7 MiB before dead
stripping, including classes a process may never use. That is unsuitable as the
default for small/Wasm consumers. The small fixed tables are already compile-time.

## Linked code size

Measure a stripped consumer with matched compiler, target features, direction,
scaffold and LTO. An `.rlib` is not deployment size. Dead stripping removes
unreachable implementations, so deleting an unused backend does not recover its
source size from a consumer. Auto links more code than conversion without `alloc`, which supplies
a smaller general path. Fixed-only five8 has a narrower contract.

The opt-in `compact` feature reduces the maximum x86 IFMA window from twelve to
eight vector groups. It removes four large unrolled kernel bodies
and increases the chunk count for some operand shapes. The current
[performance guide](docs/performance.md#linked-size-and-compact) measures the
default twelve-width policy; compact needs a separate size/timing cohort. Format,
API and the no-allocation contract are unchanged; wide12 remains
the default. Other production architectures do not use these IFMA kernels.
