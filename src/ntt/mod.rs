//! Multiplication by number-theoretic transforms modulo three primes below 2^30, and the
//! divide-and-conquer decoders that use it.
//!
//! Each `u64` limb gives two 32-bit coefficients. A product is computed modulo each
//! prime by transform, pointwise product and inverse transform, then put together by
//! Chinese remaindering (`crt.rs`) and carried into limbs. A product that would fill
//! little of a power-of-two transform is computed modulo up to three shorter
//! polynomials instead, negacyclic and cyclic, and put together by polynomial Chinese
//! remaindering ([`Plan`], [`crt()`]).

use alloc::vec::Vec;

#[cfg(any(test, feature = "__internals"))]
pub(crate) mod internals;

#[cfg(any(all(target_arch = "x86_64", target_feature = "sse2"), test))]
mod avx512;
#[cfg(test)]
mod cache_policy_tests;
mod crt;
#[cfg(all(test, miri))]
mod miri_tests;
#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
mod neon;
mod portable;
#[cfg(kani)]
mod proofs;
#[cfg(any(
    test,
    feature = "__internals",
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ),
    all(target_arch = "x86_64", target_feature = "sse2"),
    target_arch = "wasm32"
))]
pub(crate) mod radix;
#[cfg(feature = "__internals")]
pub use radix::{RadixCarryBench, radix_carry_bench};
mod tables;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod wasm;
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod x86;

use core::ptr;

#[cfg(feature = "alloc")]
use crate::dc;
use crate::dc::Multiplier;
use crate::mul;
#[cfg(feature = "cache")]
use tables::cache::CACHE_MAX_LOG;
use tables::{MAX_LOG, PRIMES, Prime, Tables, Twiddles};

/// Products whose shorter operand has fewer limbs than this use Karatsuba. On an M5 Pro,
/// starting transforms at 256-1024 limbs with Toom-3 below them made whole decodes and
/// encodes 1.03-1.9x slower.
const THRESHOLD: usize = 128;

/// Products with a prepared power use transforms when both operands have at least this
/// many limbs. They need one forward transform fewer than other products.
const PREPARED_THRESHOLD: usize = 96;

/// [`THRESHOLD`] and [`PREPARED_THRESHOLD`] when Karatsuba has the AVX-512 IFMA leaf.
/// Tuned on whole decodes on Zen 5 (`benches/threshold_tune.rs`). With cached tables a
/// transform costs less, so prepared products switch earlier. Against a prepared threshold
/// of 2048, 1280 (owned tables) took 0.85-0.93x the time from 64 KiB to 1 MiB, and 640
/// (cached) 0.92-0.94x at 32-48 KiB and 0.80-0.90x from 64 KiB. In that binary, owned tables
/// at 512-1024 were 7% slower at 32-48 KiB. One Toom-3 level on products from 1536 limbs up to these
/// thresholds changed whole decodes and encodes by -3% to +3% depending on size.
const IFMA_THRESHOLD: usize = 3072;
const IFMA_PREPARED_THRESHOLD: usize = if cfg!(feature = "cache") { 640 } else { 1280 };

/// The encoders' divide-and-conquer threshold in bytes and leaf size in chunks, tuned on
/// an M5 Pro against `encode_batched` in one binary. Smaller leaves were up to 4% faster
/// from 8 KiB up and 1-2% slower at 4-6 KiB. With NEON and on Wasm the radix route
/// takes over from its own minimum: on M5 the division tree alone wins only above 4 KiB,
/// and on Wasm only from about 3 KiB (`simd128`) or 4.3 KiB (scalar).
#[cfg(any(not(feature = "cache"), test, feature = "__internals"))]
pub(crate) const ENCODE_THRESHOLD: usize = core::cfg_select! {
    target_arch = "wasm32" => radix::MIN_BYTES,
    _ => 4096,
};
#[cfg(any(
    test,
    feature = "__internals",
    not(all(
        feature = "cache",
        any(
            all(
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            ),
            all(target_arch = "x86_64", target_feature = "sse2")
        )
    ))
))]
const ENCODE_LEAF: usize = 32;

/// The leaf size of the caching encoders, which use `encode::dc::BestLeaf`. Matrix leaves pay off
/// much larger with NEON: in one binary with loops aligned to 64 bytes (M5 Pro), 768
/// chunks was 4-8% faster than 256 from 32 KiB to 1 MiB, and within 1% of 1024 there but
/// 3-4% faster at 12 and 24 KiB. With the x86 kernels (Zen 5) 96 was best: 256 within 5%,
/// 768 39% slower at 6 KiB and 58% at 8 KiB, where the whole input became one leaf.
const CACHED_LEAF: usize = core::cfg_select! {
    all(feature = "cache", target_arch = "x86_64", target_feature = "sse2") => 96,
    all(
        feature = "cache",
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ) => 768,
    _ => ENCODE_LEAF,
};

/// Divide-and-conquer decoding with NTT multiplication and the feature-selected leaves.
/// With `cache`, twiddles through log18 and selected matrix-leaf tables are retained;
/// larger twiddles live for this call. Without `cache`, tables are owned and leaves
/// use Horner. Tables are built only when a product uses transforms.
// Not inlined: in the dispatcher it made 0-1 byte decodes 1.1-1.6x slower (Zen 5, also
// with aligned code).
#[inline(never)]
#[cfg(feature = "alloc")]
pub(crate) fn decode(
    digits: &[u8],
    zeros: usize,
    output: &mut [u8],
) -> Result<usize, crate::common::DecodeError> {
    dc::decode_parts::<dc::BestLeaf>(digits, zeros, output, &mut Ntt::new(Kernels::best()))
}

/// [`crate::dc::decode_value`] with the NTT multiplier of [`decode`].
#[cfg(all(feature = "check", feature = "alloc"))]
pub(crate) fn decode_value(
    digits: &[u8],
    zeros: usize,
    capacity: usize,
) -> Result<alloc::vec::Vec<u64>, crate::common::DecodeError> {
    dc::decode_value::<dc::BestLeaf>(digits, zeros, capacity, &mut Ntt::new(Kernels::best()))
}

/// Large encoding with NTT multiplication. NEON, x86 AVX2/AVX-512 and Wasm use a multiplication
/// tree in base 58^5 when the input size is within its range. Other cases retain
/// the division tree and feature-selected leaves. Both routes retain twiddles
/// through log18 with `cache`; larger twiddles are owned per call. Powers,
/// prepared transforms and scratch remain local to the conversion.
// Not inlined: in the dispatcher its frame made 64-byte encodes 4-6% slower (M5, also
// with aligned code).
#[inline(never)]
pub(crate) fn encode(
    zeros: usize,
    input: &[u8],
    output: &mut [u8],
) -> Result<usize, crate::BufferTooSmall> {
    #[cfg(any(
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        all(target_arch = "x86_64", target_feature = "sse2"),
        target_arch = "wasm32"
    ))]
    if let Some(result) = radix::try_encode(zeros, input, output) {
        return result;
    }
    let m = &mut Ntt::new(Kernels::best());
    crate::encode::dc::encode_parts::<crate::encode::dc::BestLeaf>(
        zeros,
        input,
        output,
        m,
        CACHED_LEAF,
    )
}

#[cfg(all(feature = "check", feature = "alloc"))]
// Not inlined, as `encode`.
#[inline(never)]
pub(crate) fn encode_staged(
    zeros: usize,
    end: usize,
    output: &mut [u8],
) -> Result<usize, crate::BufferTooSmall> {
    #[cfg(any(
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        all(target_arch = "x86_64", target_feature = "sse2"),
        target_arch = "wasm32"
    ))]
    if let Some(result) = radix::try_encode_staged(zeros, end, output) {
        return result;
    }
    crate::encode::dc::encode_staged::<crate::encode::dc::BestLeaf>(
        zeros,
        end,
        output,
        &mut Ntt::new(Kernels::best()),
        CACHED_LEAF,
    )
}

/// The [`Multiplier`] of the NTT decoders.
pub(crate) struct Ntt {
    /// Bypass the cache for owned-table comparisons in tests and benchmarks.
    #[cfg(all(feature = "cache", any(test, feature = "__internals")))]
    force_owned: bool,
    kernels: Kernels,
    /// Largest tables to use: longer products are split. [`MAX_LOG`] except in tests.
    max_log: u32,
    /// [`THRESHOLD`] and [`PREPARED_THRESHOLD`], or their IFMA values.
    threshold: usize,
    prepared_threshold: usize,
    /// Table size selected by `prepare`, without building a table yet.
    log: Option<u32>,
    owned: Option<Tables>,
    #[cfg(feature = "cache")]
    shared: Option<&'static Tables>,
    /// Forward transforms of the prepared powers, by index.
    powers: Vec<Option<Prepared>>,
    /// Backing storage for prepared power transforms when using heap storage.
    power_data: Vec<i32>,
    /// Number of `i32` entries already written into the caller-owned power arena.
    arena_used: usize,
    /// Whether `powers` entries currently index into the caller-owned arena rather than
    /// [`Self::power_data`].
    powers_in_arena: bool,
    /// Reserved transform points per prime from [`Multiplier::reserve_powers`], applied
    /// lazily on the first prepared power so calls below the threshold allocate nothing.
    reserved_power_points: usize,
    /// Reserved slot count for [`Self::powers`], applied lazily on first prepared power.
    reserved_power_slots: usize,
}

impl Ntt {
    /// With the thresholds for this CPU and the table policy selected by `cache`.
    pub(crate) fn new(kernels: Kernels) -> Self {
        let (threshold, prepared_threshold) = match mul::ifma_threshold() {
            0 => (THRESHOLD, PREPARED_THRESHOLD),
            _ => (IFMA_THRESHOLD, IFMA_PREPARED_THRESHOLD),
        };
        Ntt {
            #[cfg(all(feature = "cache", any(test, feature = "__internals")))]
            force_owned: false,
            kernels,
            max_log: MAX_LOG,
            threshold,
            prepared_threshold,
            log: None,
            owned: None,
            #[cfg(feature = "cache")]
            shared: None,
            powers: Vec::new(),
            power_data: Vec::new(),
            arena_used: 0,
            powers_in_arena: false,
            reserved_power_points: 0,
            reserved_power_slots: 0,
        }
    }

    /// Initialize tables only when a product will use transforms.
    fn ensure_tables(&mut self) {
        let log = self.log.expect("prepare runs first");
        #[cfg(all(feature = "cache", any(test, feature = "__internals")))]
        if self.force_owned {
            self.owned.get_or_insert_with(|| Tables::new(log));
            return;
        }
        #[cfg(feature = "cache")]
        if log <= CACHE_MAX_LOG {
            self.shared.get_or_insert_with(|| Tables::cached(log));
            return;
        }
        self.owned.get_or_insert_with(|| Tables::new(log));
    }

    /// Borrow the selected table with kernels and prepared powers after initialization.
    fn initialized_tables(&self) -> &Tables {
        #[cfg(feature = "cache")]
        if let Some(table) = self.shared {
            return table;
        }
        self.owned.as_ref().expect("ensure_tables runs first")
    }

    /// `b`'s forward transforms for products of up to `len >= b.len()` limbs. `None` if
    /// `b` is below `prepared_threshold` or the tables are too short.
    fn prepare_operand(&mut self, b: &[u64], len: usize) -> Option<Prepared> {
        if b.len() < self.prepared_threshold {
            return None;
        }
        let log = log_len(len);
        if log > self.log.expect("prepare runs first") {
            return None;
        }
        self.ensure_tables();
        let n = 1 << log;
        let needed = PRIMES.len() * n;
        if self.power_data.is_empty() && self.reserved_power_points != 0 {
            let reserve = PRIMES
                .len()
                .saturating_mul(self.reserved_power_points)
                .max(needed);
            self.power_data.reserve_exact(reserve);
        }
        let offset = self.power_data.len();
        self.power_data.resize(offset + needed, 0);
        let t = {
            #[cfg(feature = "cache")]
            {
                self.shared
                    .unwrap_or_else(|| self.owned.as_ref().expect("ensure_tables runs first"))
            }
            #[cfg(not(feature = "cache"))]
            {
                self.owned.as_ref().expect("ensure_tables runs first")
            }
        };
        let data = &mut self.power_data[offset..offset + needed];
        for ((f, p), tw) in data.chunks_exact_mut(n).zip(PRIMES).zip(&t.tw) {
            (self.kernels.load)(f, b, p);
            (self.kernels.forward)(f, p, tw);
        }
        Some(Prepared {
            log,
            addr: b.as_ptr().addr(),
            len: b.len(),
            offset,
        })
    }

    /// Like [`Self::prepare_operand`], writing the forward transforms into `arena`.
    fn prepare_operand_in(&mut self, b: &[u64], len: usize, arena: &mut [u64]) -> Option<Prepared> {
        if b.len() < self.prepared_threshold {
            return None;
        }
        let log = log_len(len);
        if log > self.log.expect("prepare runs first") {
            return None;
        }
        self.ensure_tables();
        let n = 1 << log;
        let needed = PRIMES.len() * n;
        let arena_i32 = as_i32(arena);
        let offset = self.arena_used;
        assert!(
            offset
                .checked_add(needed)
                .is_some_and(|end| end <= arena_i32.len()),
            "power arena too small"
        );
        self.arena_used = offset + needed;
        self.powers_in_arena = true;
        let t = {
            #[cfg(feature = "cache")]
            {
                self.shared
                    .unwrap_or_else(|| self.owned.as_ref().expect("ensure_tables runs first"))
            }
            #[cfg(not(feature = "cache"))]
            {
                self.owned.as_ref().expect("ensure_tables runs first")
            }
        };
        let data = &mut arena_i32[offset..offset + needed];
        for ((f, p), tw) in data.chunks_exact_mut(n).zip(PRIMES).zip(&t.tw) {
            (self.kernels.load)(f, b, p);
            (self.kernels.forward)(f, p, tw);
        }
        Some(Prepared {
            log,
            addr: b.as_ptr().addr(),
            len: b.len(),
            offset,
        })
    }

    fn plan_powers(&self, plans: &[(usize, usize)]) -> (usize, usize) {
        let Some(limit) = self.log else {
            return (0, 0);
        };
        let mut total_points = 0usize;
        let mut max_slot = 0usize;
        for (i, &(operand_limbs, prod_len)) in plans.iter().enumerate() {
            if operand_limbs < self.prepared_threshold {
                continue;
            }
            let log = log_len(prod_len);
            if log <= limit {
                total_points = total_points.saturating_add(1usize << log);
                max_slot = i + 1;
            }
        }
        (total_points, max_slot)
    }

    fn store_power(&mut self, i: usize, f: Option<Prepared>) {
        if self.powers.len() <= i {
            if f.is_none() {
                return;
            }
            if self.powers.is_empty() && self.reserved_power_slots > i {
                self.powers.reserve_exact(self.reserved_power_slots);
            }
            self.powers.resize_with(i + 1, || None);
        }
        self.powers[i] = f;
    }
}

/// Cyclic forward transforms of a prepared power `b`, `2^log` points per prime, one prime
/// after the other.
///
/// They hold, mod q, every transform of `b` that a product of at most `2^log` points
/// takes. In bit-reversed order, the first `d` values are the `d`-point transform of
/// `b mod (x^d - 1)`, and values `d..2 d` the twisted one of `b mod (x^d + 1)`, for every
/// power of two `d < 2^log`: they are the frequencies `j 2^log / d` and
/// `(2 j + 1) 2^log / (2 d)`. The values are in `(-q, q)`.
struct Prepared {
    log: u32,
    /// Address and length of the power, to check that `mul_power` got it.
    addr: usize,
    len: usize,
    /// Start index in [`Ntt::power_data`] of this power's `3 * 2^log` values.
    offset: usize,
}

impl Prepared {
    fn is(&self, b: &[u64]) -> bool {
        (self.addr, self.len) == (b.as_ptr().addr(), b.len())
    }

    /// The transforms for prime `j`.
    fn prime<'a>(&self, data: &'a [i32], j: usize) -> &'a [i32] {
        debug_assert!(j < PRIMES.len());
        let start = self.offset + (j << self.log);
        let end = start + (1 << self.log);
        &data[start..end]
    }
}

impl Multiplier for Ntt {
    fn prepare(&mut self, len: usize) {
        // Products longer than the tables serve would be split.
        self.log = Some(log_len(len).clamp(5, self.max_log));
        self.owned.take();
        #[cfg(feature = "cache")]
        self.shared.take();
        self.powers.clear();
        self.power_data.clear();
        self.arena_used = 0;
        self.powers_in_arena = false;
        self.reserved_power_points = 0;
        self.reserved_power_slots = 0;
    }

    fn reserve_powers(&mut self, plans: &[(usize, usize)]) -> bool {
        let (total_points, max_slot) = self.plan_powers(plans);
        self.reserved_power_points = total_points;
        self.reserved_power_slots = max_slot;
        total_points != 0
    }

    fn reserve_power_arena(&mut self, plans: &[(usize, usize)]) -> usize {
        let (total_points, max_slot) = self.plan_powers(plans);
        self.reserved_power_points = 0;
        self.reserved_power_slots = max_slot;
        if total_points == 0 {
            return 0;
        }
        // `PRIMES.len() * total_points` `i32`s plus up to 7 limbs for 64-byte alignment
        // (`as_i32`).
        PRIMES
            .len()
            .saturating_mul(total_points)
            .div_ceil(2)
            .saturating_add(7)
    }

    fn clear_powers(&mut self) {
        self.powers = Vec::new();
        self.power_data = Vec::new();
        self.arena_used = 0;
        self.powers_in_arena = false;
        self.reserved_power_points = 0;
        self.reserved_power_slots = 0;
    }
    #[inline]
    fn scratch_len(&self, n: usize) -> usize {
        match self.log {
            None => scratch_len(n),
            Some(log) => capped_scratch_len(n, log),
        }
    }

    fn mul(&mut self, out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
        if a.len().min(b.len()) < self.threshold.max(1) {
            return mul::mul(out, a, b, scratch);
        }
        let limit = self.log.expect("prepare runs first");
        self.ensure_tables();
        mul_with_limit(
            out,
            a,
            b,
            scratch,
            self.initialized_tables(),
            &self.kernels,
            self.threshold,
            limit,
        );
    }

    fn prepare_power(&mut self, i: usize, b: &[u64], len: usize) {
        let f = self.prepare_operand(b, len);
        self.store_power(i, f);
    }

    fn prepare_power_in(&mut self, i: usize, b: &[u64], len: usize, arena: &mut [u64]) {
        if arena.is_empty() {
            self.prepare_power(i, b, len);
            return;
        }
        let f = self.prepare_operand_in(b, len, arena);
        self.store_power(i, f);
    }

    fn mul_power(&mut self, out: &mut [u64], a: &[u64], i: usize, b: &[u64], s: &mut [u64]) {
        // `b` is the prepared power, and the product fits its transforms, so also the
        // tables. When `a` is `b`, the square takes `a`'s transforms from them too.
        if !self.powers_in_arena
            && let Some(f) = self.powers.get(i).and_then(Option::as_ref).filter(|f| {
                f.is(b) && a.len() >= self.prepared_threshold && log_len(a.len() + b.len()) <= f.log
            })
        {
            // Preparing `f` initialized the tables, and `prepare` clears both.
            transform(
                out,
                a,
                b,
                s,
                self.initialized_tables(),
                &self.kernels,
                Some((f, &self.power_data)),
            );
        } else {
            self.mul(out, a, b, s);
        }
    }

    fn mul_power_in(
        &mut self,
        out: &mut [u64],
        a: &[u64],
        i: usize,
        b: &[u64],
        s: &mut [u64],
        arena: &[u64],
    ) {
        if !self.powers_in_arena {
            self.mul_power(out, a, i, b, s);
            return;
        }
        if let Some(f) = self.powers.get(i).and_then(Option::as_ref).filter(|f| {
            f.is(b) && a.len() >= self.prepared_threshold && log_len(a.len() + b.len()) <= f.log
        }) {
            let data = as_i32_ref(arena);
            transform(
                out,
                a,
                b,
                s,
                self.initialized_tables(),
                &self.kernels,
                Some((f, data)),
            );
        } else {
            self.mul(out, a, b, s);
        }
    }

    /// The power of two `L >= n` when its `2 L`-point cyclic transform, which the tables
    /// must serve, is shorter than the pieces of a full product, and the operands are long
    /// enough for transforms at all.
    fn wrap_len(&self, n: usize, full: usize) -> Option<usize> {
        if n < self.threshold {
            return None;
        }
        let l = n.next_power_of_two().max(4);
        let fits = log_len(l) <= self.log.expect("prepare runs first");
        (fits && 2 * l < Plan::new(full).width()).then_some(l)
    }

    fn wrapped_scratch_len(&self, l: usize, _n: usize) -> usize {
        // Folded operands, then four arrays of `2 L` `i32`s after at most 7 limbs that
        // align them ([`as_i32`]).
        wrapped_storage(l)
    }

    fn mul_wrapped(&mut self, out: &mut [u64], a: &[u64], b: &[u64], s: &mut [u64]) {
        self.ensure_tables();
        wrapped(out, a, b, s, self.initialized_tables(), &self.kernels, None);
    }

    fn mul_power_wrapped(
        &mut self,
        out: &mut [u64],
        a: &[u64],
        i: usize,
        b: &[u64],
        s: &mut [u64],
    ) {
        self.ensure_tables();
        let f = (!self.powers_in_arena)
            .then(|| {
                self.powers
                    .get(i)
                    .and_then(Option::as_ref)
                    .filter(|f| f.is(b) && log_len(out.len()) <= f.log)
                    .map(|f| (f, self.power_data.as_slice()))
            })
            .flatten();
        wrapped(out, a, b, s, self.initialized_tables(), &self.kernels, f);
    }
}

/// `out = a * b mod (β^L - 1)` for `L = out.len()`, a power of two whose `2 L` points `t`
/// serves, as some value in `[0, β^L - 1]`: one cyclic transform per prime, of the
/// operands folded modulo `β^L - 1`. A prepared `b`'s transforms come from `fb`: their
/// first `2 L` values are those of `b mod (x^(2 L) - 1)` (see [`Prepared`]).
///
/// Each coefficient of the cyclic product sums at most `2 L <= 2^23` products of 32-bit
/// coefficients, so it is below `2^87 < q1 q2 q3`, and Garner's CRT recovers it.
fn wrapped(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    scratch: &mut [u64],
    t: &Tables,
    k: &Kernels,
    fb: Option<(&Prepared, &[i32])>,
) {
    wrapped_policy(out, a, b, scratch, t, k, fb, false);
}

#[allow(
    clippy::too_many_arguments,
    reason = "same arguments as the existing wrapped NTT entry"
)]
// The policy is public, selected by the entry point, never by operand data.
// When both variants are reachable, keep the expensive orchestration shared.
// The regular build can still specialize away the unused policy.
#[cfg_attr(feature = "__internals", inline(never))]
fn wrapped_policy(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    scratch: &mut [u64],
    t: &Tables,
    k: &Kernels,
    fb: Option<(&Prepared, &[i32])>,
    ct: bool,
) {
    let l = out.len();
    let n = 2 * l;
    debug_assert!(l.is_power_of_two() && n >= 8 && n.trailing_zeros() <= t.log);
    let (fa, scratch) = scratch.split_at_mut(l);
    let (fold_b, scratch) = scratch.split_at_mut(l);
    let a = if a.len() > l {
        if ct {
            mul::fold_wrapped_policy::<true>(fa, a);
        } else {
            mul::fold_wrapped(fa, a);
        }
        &*fa
    } else {
        a
    };
    let b = if fb.is_none() && b.len() > l {
        if ct {
            mul::fold_wrapped_policy::<true>(fold_b, b);
        } else {
            mul::fold_wrapped(fold_b, b);
        }
        &*fold_b
    } else {
        b
    };
    let (r1, rest) = as_i32(scratch).split_at_mut(n);
    let (r2, rest) = rest.split_at_mut(n);
    let (r3, rest) = rest.split_at_mut(n);
    let tmp = &mut rest[..n];
    let rs = [&mut *r1, &mut *r2, &mut *r3];
    for (j, ((r, p), tw)) in rs.into_iter().zip(PRIMES).zip(&t.tw).enumerate() {
        (k.load)(r, a, p);
        (k.forward)(r, p, tw);
        if let Some((f, data)) = fb {
            (k.pointwise)(r, &f.prime(data, j)[..n], p);
        } else {
            (k.load)(tmp, b, p);
            (k.forward)(tmp, p, tw);
            (k.pointwise)(r, tmp, p);
        }
        (k.inverse)(r, p, tw);
    }
    (k.garner)([&mut *r1, &mut *r2, &mut *r3]);
    crt::carry_wrapped(out, [r1, r2, r3], ct);
}

fn wrapped_storage(l: usize) -> usize {
    6 * l + 7
}

#[cfg(all(test, feature = "__internals"))]
#[test]
fn wrapped_bench_reserves_alignment_slack() {
    for n in [4, 8, 32, 256] {
        let mut plan = WrappedCarryBench::new(n, true);
        assert!(plan.scratch.len() >= 6 * n + 7);
        let mut out = vec![0; n];
        plan.run::<true>(&mut out, &[1], &[1]);
        assert_eq!(out[0], 1);
        assert!(out[1..].iter().all(|&x| x == 0));
    }
}

/// Benchmark plan for wrapped multiplication with public dimensions. Tables and
/// scratch are allocated once, outside the timed calls. Not a public CT guarantee.
#[cfg(feature = "__internals")]
pub struct WrappedCarryBench {
    tables: Tables,
    kernels: Kernels,
    scratch: Vec<u64>,
    len: usize,
}

#[cfg(feature = "__internals")]
impl WrappedCarryBench {
    /// Create a plan for a power-of-two output length of at least four limbs.
    #[must_use]
    pub fn new(len: usize, portable: bool) -> Self {
        assert!(len.is_power_of_two() && (4..=1 << (MAX_LOG - 1)).contains(&len));
        Self {
            tables: Tables::new((2 * len).ilog2().max(5)),
            kernels: if portable {
                Kernels::portable()
            } else {
                Kernels::best()
            },
            scratch: vec![0; wrapped_storage(len)],
            len,
        }
    }

    /// Replay just CRT reconstruction and end-around carry. Call run first.
    /// The three Garner planes survive `carry_wrapped` unchanged. Use the same
    /// aligned view as `wrapped_policy`, including its two folding buffers.
    pub fn carry_only<const CT: bool>(&self, out: &mut [u64]) {
        assert_eq!(out.len(), self.len);
        let n = 2 * self.len;
        let (r1, rest) = as_i32_ref(&self.scratch[n..]).split_at(n);
        let (r2, rest) = rest.split_at(n);
        crt::carry_wrapped(out, [r1, r2, &rest[..n]], CT);
    }

    /// Compare the current and fixed-work folding/end-around-carry policies.
    pub fn run<const CT: bool>(&mut self, out: &mut [u64], a: &[u64], b: &[u64]) {
        assert_eq!(out.len(), self.len);
        wrapped_policy(
            out,
            a,
            b,
            &mut self.scratch,
            &self.tables,
            &self.kernels,
            None,
            CT,
        );
    }
}

/// One backend's kernels. Each works on one prime's residues, which stay in `(-q, q)`.
#[derive(Clone, Copy)]
pub(crate) struct Kernels {
    /// Writes the 32-bit halves of `limbs`, least significant first, to `dst`, reduced
    /// into `(-q, q)`, and zeroes the rest of `dst`.
    pub load: fn(dst: &mut [i32], limbs: &[u64], p: Prime),
    /// Cyclic CT forward transform: natural order in, bit-reversed order out. `a.len()`
    /// is a power of two, at least 8. `tw` serves at least `a.len() / 2` roots.
    pub forward: fn(a: &mut [i32], p: Prime, tw: &Twiddles),
    /// Negacyclic CT forward transform: natural order in, bit-reversed order out at odd
    /// frequencies, without a separate twist pass. `a.len()` is a power of two, at least
    /// 8. `tw` serves at least `a.len()` roots.
    pub forward_nega: fn(a: &mut [i32], p: Prime, tw: &Twiddles),
    /// Cyclic GS inverse transform: bit-reversed order in, natural order out, times
    /// `a.len()`. `tw` serves at least `a.len() / 2` roots.
    pub inverse: fn(a: &mut [i32], p: Prime, tw: &Twiddles),
    /// Negacyclic GS inverse transform: bit-reversed order in, natural order out, times
    /// `a.len()`, without a separate untwist pass. `tw` serves at least `a.len()` roots.
    pub inverse_nega: fn(a: &mut [i32], p: Prime, tw: &Twiddles),
    /// `a[i] = a[i] * b[i] / a.len()`.
    pub pointwise: fn(a: &mut [i32], b: &[i32], p: Prime),
    /// [`Kernels::pointwise`] of `a` with itself: `a[i] = a[i]^2 / a.len()`.
    pub square: fn(a: &mut [i32], p: Prime),
    /// In place: `r1` to `[0, q1)`, `r2` to `v2`, `r3` to `v3` (see `crt.rs`). The
    /// lengths are equal and a multiple of 4.
    pub garner: fn(r: [&mut [i32]; 3]),
    /// Adds the 32-bit halves of `limbs` to the start of `dst`, or with `sub` subtracts
    /// them.
    pub load_add: fn(dst: &mut [i32], limbs: &[u64], p: Prime, sub: bool),
    /// Subtracts `x^start src` from `dst`, modulo `x^d + 1` (`neg`) or `x^d - 1`, for
    /// `d = dst.len()`. `start`, `src.len()` and `d` are multiples of 4.
    pub fold_sub: fn(dst: &mut [i32], src: &[i32], start: usize, neg: bool, p: Prime),
    /// `(lo[i], hi[i]) = ((hi[i] + lo[i]) / 2, (hi[i] - lo[i]) / 2)`. The lengths are
    /// equal and a multiple of 4.
    pub halves: fn(lo: &mut [i32], hi: &mut [i32], p: Prime),
    /// [`crt()`] for one negacyclic piece of `m` coefficients. `r.len() - m` is a
    /// multiple of 4 below `m`.
    pub pair: fn(r: &mut [i32], m: usize, p: Prime),
}

impl Kernels {
    /// The fastest kernels for this CPU: NEON on aarch64; SIMD128 on Wasm built with it;
    /// on `x86_64` those of `avx512.rs`
    /// with AVX-512F, the rest the portable ones compiled for AVX-512 or AVX2 when
    /// available.
    pub fn best() -> Self {
        core::cfg_select! {
            all(target_arch = "aarch64", target_endian = "little", target_feature = "neon") => {
                Kernels::neon()
            }
            all(target_arch = "x86_64", target_feature = "sse2") => {
                avx512::kernels().or_else(x86::kernels).unwrap_or_else(Kernels::portable)
            }
            all(target_arch = "wasm32", target_feature = "simd128") => Kernels::wasm(),
            _ => Kernels::portable(),
        }
    }
}

/// Scratch limbs [`mul_with`] needs when no operand is longer than `n` limbs.
///
/// - Transform: let `p = (2 (a + b)).next_multiple_of(8) <= 4 n + 6` and `t` its
///   largest power of two. A cyclic plan needs `2 L` limbs: `L = p`, or `p > 7 L / 8`,
///   except for `L <= 256` where the minimum cyclic rest prevents splitting;
///   those small cyclic plans also fit `12 n + 128` directly.
///   One negacyclic piece needs `sums + 2 t + 3 c / 2` limbs, where `sums` is `0`, `c`,
///   or `2 c` depending on whether operands can exceed [`SUMS_BLOCKS`] blocks of `c`: at
///   most `11 t / 4` limbs (at `c = t / 2`, `sums = 0`). Two pieces need
///   `sums + 11 t / 4 + 3 c / 2 <= 25 t / 8` limbs (at `c = t / 4`, `sums = 0`).
///   Each plan's workspace grows monotonically from `t` through `2 t`
///   (`2 t < 11 t / 4 < 25 t / 8 < 4 t`). Adding rounding and at most 7 alignment limbs
///   ([`as_i32`]) fits `12 n + 128` in every case. Squares reuse the temporary for large
///   inverse roots.
/// - Within the transform limit, the workspace for `Plan::new(2 n)` already dominates
///   every smaller product. With 128 spare limbs and the linear cap, the result is
///   between `8 n + 128` and `12 n + 128`. Larger inputs keep the linear bound.
/// - Blocks (`2 a <= b`): `2 a + scratch_len(a) <= 14 a + 128 <= 7 n + 128`.
/// - Split (`b / 2 < a <= b`): at most `b + 1` limbs, then products of at most
///   `ceil(b / 2)` limbs: at most `7 b + 135 <= 8 b + 128` since `b >= 9`
///   (`a + b > 16`, because the tables serve at least 32 points).
/// - DC: `n / 2 + scratch_len(n / 2) <= 6.5 n + 128 <= 8 n + 128`.
/// - Below the threshold: [`mul::scratch_len`], which the result is never below.
#[inline]
pub(crate) fn scratch_len(n: usize) -> usize {
    let linear = 12 * n + 128;
    let bound = if n != 0 && n <= (1usize << (MAX_LOG - 2)) {
        let plan = Plan::new(2 * n);
        let prefix = match plan.k {
            0 => 2 * plan.cyc,
            _ => pieces_sums_limbs(&plan) + (3 * plan.width() + plan.nega[0]) / 2,
        };
        (prefix + 128).min(linear)
    } else {
        linear
    };
    mul::scratch_len(n).max(bound)
}

/// Scratch envelope when `prepare` limits transforms to `2^log` points. Any transform
/// product has at most `2 * cap` limbs, so the ordinary envelope at `cap` covers it.
/// A larger product splits into four; its temporary uses at most `n + 1` limbs and
/// children have at most `ceil(n / 2)` limbs. Blocks use at most `n` limbs before a
/// child of at most `n / 2`. The second term covers both using the ordinary envelope
/// for those children, and satisfies the growth needed by `dc_scratch_len` too.
/// At a power-of-two `cap`, the ordinary envelope is `8 * cap + 128`. When `n >> cap`,
/// the child term can dip below Karatsuba's `5 * n + 64`, so `mul::scratch_len(n)` is
/// included explicitly. Requires `5 <= log <= MAX_LOG` and a representable ordinary
/// `12 * n + 128`.
#[inline]
fn capped_scratch_len(n: usize, log: u32) -> usize {
    let cap = 1usize << (log - 2);
    if n <= cap {
        scratch_len(n)
    } else {
        (8 * cap + 128)
            .max(n + 1 + scratch_len(n.div_ceil(2)))
            .max(mul::scratch_len(n))
    }
}

/// `log2` of the transform length for a product of `len` limbs: at least `2 len` points
/// (two 32-bit coefficients per limb), and at least 8.
fn log_len(len: usize) -> u32 {
    (2 * len).max(8).next_power_of_two().trailing_zeros()
}

/// `out = a * b`. Requires `out.len() == a.len() + b.len()`, `t.log >= 5`, and
/// `scratch.len() >= capped_scratch_len(n, t.log)`, where `n` is the longer operand
/// length; `scratch` may hold anything.
///
/// Uses Karatsuba when the shorter operand is below `threshold` limbs, and splits
/// products too long for `t`.
#[cfg(test)]
pub(crate) fn mul_with(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    scratch: &mut [u64],
    t: &Tables,
    k: &Kernels,
    threshold: usize,
) {
    mul_with_limit(out, a, b, scratch, t, k, threshold, t.log);
}

/// [`mul_with`] with transforms capped at `2^limit` points (`5 <= limit <= t.log`), so a
/// caller borrowing a larger cached table still fits `capped_scratch_len(n, limit)`.
#[allow(
    clippy::too_many_arguments,
    reason = "internal NTT dispatch passes table, kernels, threshold and prepared log cap"
)]
fn mul_with_limit(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    scratch: &mut [u64],
    t: &Tables,
    k: &Kernels,
    threshold: usize,
    limit: u32,
) {
    debug_assert_eq!(out.len(), a.len() + b.len());
    debug_assert!((5..=t.log).contains(&limit));
    let (a, b) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if a.len() < threshold.max(1) {
        mul::mul(out, a, b, scratch);
    } else if 2 * a.len() <= b.len() {
        mul::mul_blocks(out, a, b, scratch, |o, x, y, s| {
            mul_with_limit(o, x, y, s, t, k, threshold, limit)
        });
    } else if log_len(a.len() + b.len()) > limit {
        split(out, a, b, scratch, t, k, threshold, limit);
    } else {
        transform(out, a, b, scratch, t, k, None);
    }
}

/// `out = a * b` from the four products of the halves of `a` and of `b`, each a quarter
/// of the work. Requires `b.len() / 2 < a.len() <= b.len()`. When `a` and `b` are the
/// same slice, so are the operands of the two diagonal products, so those square too.
#[allow(
    clippy::too_many_arguments,
    reason = "matches mul_with_limit during recursive splitting"
)]
fn split(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    scratch: &mut [u64],
    t: &Tables,
    k: &Kernels,
    threshold: usize,
    limit: u32,
) {
    let (ha, hb) = (a.len() / 2, b.len() / 2);
    let (tmp, scratch) = scratch.split_at_mut(a.len() - ha + b.len() - hb);
    out.fill(0);
    for (i, x) in [(0, &a[..ha]), (ha, &a[ha..])] {
        for (j, y) in [(0, &b[..hb]), (hb, &b[hb..])] {
            let tmp = &mut tmp[..x.len() + y.len()];
            mul_with_limit(tmp, x, y, scratch, t, k, threshold, limit);
            // The partial sums never exceed `a * b`, so nothing carries out.
            let carry = mul::add_assign(&mut out[i + j..], tmp);
            debug_assert!(!carry);
        }
    }
}

/// `out = a * b` by transforms of up to `L = 2^log_len(a.len() + b.len())` points, which
/// `t` must serve: one cyclic transform of `L` points per prime, or the shorter pieces of
/// a [`Plan`]. When `a` and `b` are the same slice, squares: one forward transform per
/// prime instead of two. So does a prepared `b`, whose transforms `fb` holds; it needs
/// `log_len(a.len() + b.len()) <= fb.log`. Squaring a prepared `b` takes no forward
/// transform.
fn transform(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    scratch: &mut [u64],
    t: &Tables,
    k: &Kernels,
    fb: Option<(&Prepared, &[i32])>,
) {
    let plan = Plan::new(a.len() + b.len());
    if !plan.nega().is_empty() {
        return pieces(out, a, b, scratch, t, k, &plan, fb);
    }
    let n = plan.cyc;
    let (r1, rest) = as_i32(scratch).split_at_mut(n);
    let (r2, rest) = rest.split_at_mut(n);
    let (r3, rest) = rest.split_at_mut(n);
    let tmp = &mut rest[..n];
    let rs = [&mut *r1, &mut *r2, &mut *r3];
    for (j, ((r, p), tw)) in rs.into_iter().zip(PRIMES).zip(&t.tw).enumerate() {
        let f = fb.map(|(f, data)| &f.prime(data, j)[..n]);
        match f {
            Some(f) if ptr::eq(a, b) => r.copy_from_slice(f),
            _ => {
                (k.load)(r, a, p);
                (k.forward)(r, p, tw);
            }
        }
        if ptr::eq(a, b) {
            (k.square)(r, p);
        } else if let Some(f) = f {
            (k.pointwise)(r, f, p);
        } else {
            (k.load)(tmp, b, p);
            (k.forward)(tmp, p, tw);
            (k.pointwise)(r, tmp, p);
        }
        (k.inverse)(r, p, tw);
    }
    // Only the first `2 * out.len() <= n` coefficients can be non-zero.
    let m = (2 * out.len()).next_multiple_of(4);
    (k.garner)([&mut r1[..m], &mut r2[..m], &mut r3[..m]]);
    crt::carry(out, [r1, r2, r3]);
}

/// The transforms for a product of `len` limbs: modulo `x^m + 1` for each `m` in
/// [`Plan::nega`] (descending), and modulo `x^cyc - 1` with `cyc` below all of them.
/// The moduli are coprime: `x^m + 1` vanishes exactly at the elements of order `2 m`,
/// and those of `x^cyc - 1` have order at most `cyc`.
///
/// With `p = 2 len` coefficients rounded up to a multiple of 8 and `t` the largest power
/// of two not above it: `x^t + 1` and a cyclic rest when that rest is shorter than `t`
/// (`p <= 3 t / 2`); else `x^t + 1`, `x^(t/2) + 1` and a rest shorter than `t / 2`
/// (`p <= 7 t / 4`); else one cyclic transform of `L = 2 t` points. More pieces cost
/// more passes than the padding they save (measured). The rest is a power of two of at
/// least 64 points: folding an operand into fewer, and summing the larger piece's blocks
/// into them in `pair` or [`crt()`], are long chains of dependent additions. An 8-point
/// rest made products just above a power of two about 10% slower (measured).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Plan {
    nega: [usize; 2],
    k: usize,
    cyc: usize,
}

impl Plan {
    fn new(len: usize) -> Self {
        Self::for_points(2 * len)
    }

    /// Transform plan for a product of `coeffs` coefficients.
    fn for_points(coeffs: usize) -> Self {
        let p = coeffs.max(8).next_multiple_of(8);
        let top = 1 << p.ilog2();
        let cyc = |r: usize| r.next_power_of_two().max(64);
        if p > top && cyc(p - top) < top {
            return Plan {
                nega: [top, 0],
                k: 1,
                cyc: cyc(p - top),
            };
        }
        if p > top + top / 2 && cyc(p - top - top / 2) < top / 2 {
            return Plan {
                nega: [top, top / 2],
                k: 2,
                cyc: cyc(p - top - top / 2),
            };
        }
        Plan {
            nega: [0; 2],
            k: 0,
            cyc: p.next_power_of_two(),
        }
    }

    fn nega(&self) -> &[usize] {
        &self.nega[..self.k]
    }

    /// Coefficients the pieces cover: at least `2 len`, at most `L`.
    fn width(&self) -> usize {
        self.nega().iter().sum::<usize>() + self.cyc
    }

    /// Length of the largest transform piece in this plan.
    #[cfg(any(
        test,
        feature = "__internals",
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        all(target_arch = "x86_64", target_feature = "sse2"),
        target_arch = "wasm32"
    ))]
    fn max_piece(&self) -> usize {
        if self.k == 0 { self.cyc } else { self.nega[0] }
    }
}

/// `out = a * b` from the pieces of `plan`, which has some `nega`: for each prime, `c mod
/// (x^m + 1)` for each `m` there and `c mod (x^cyc - 1)`, with `c` the product of the
/// coefficient polynomials, put together by [`crt()`]. Squares, and takes a prepared
/// `b`'s transforms from `fb`, as [`transform`] does.
///
/// Modulo `x^m + 1` runs directly with [`Kernels::forward_nega`] and
/// [`Kernels::inverse_nega`] using `zeta[..m]`, with no twist or untwist passes, so `t`
/// must serve `2 m <= L` points.
///
/// An operand has fewer than `2 m` coefficients for the first `m` in `nega`, so [`fold`]
/// adds at most three blocks to a negacyclic piece. It can span thousands of blocks of
/// the cyclic rest, which [`sums`] folds once for all primes.
#[allow(
    clippy::too_many_arguments,
    reason = "Pass the product slices, transform plan, and optional prepared operand directly"
)]
fn pieces(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    scratch: &mut [u64],
    t: &Tables,
    k: &Kernels,
    plan: &Plan,
    fb: Option<(&Prepared, &[i32])>,
) {
    let width = plan.width();
    debug_assert!(2 * out.len() <= width);
    let (sa, scratch) = if needs_sums(plan.cyc, a) {
        let (s, scratch) = scratch.split_at_mut(plan.cyc);
        (sums(s, a), scratch)
    } else {
        (None, scratch)
    };
    let (sb, scratch) = if !ptr::eq(a, b) && fb.is_none() && needs_sums(plan.cyc, b) {
        let (s, scratch) = scratch.split_at_mut(plan.cyc);
        (sums(s, b), scratch)
    } else {
        (None, scratch)
    };
    let (r, tmp) = as_i32(scratch).split_at_mut(3 * width);
    for (j, ((r, p), tw)) in r.chunks_exact_mut(width).zip(PRIMES).zip(&t.tw).enumerate() {
        let f = fb.map(|(f, data)| f.prime(data, j));
        // `x = a b` modulo `x^d + 1` (`nega`) or `x^d - 1`, for `d = x.len()`:
        // `b`'s transform is at `d..2 d` or `..d` in `f` (see [`Prepared`]).
        let mut product = |x: &mut [i32], nega: bool| {
            // An operand's coefficients for `x`, from its sums for the cyclic rest.
            let load = |x: &mut [i32], v: &[u64], s: Option<&[u64]>| match s {
                Some(s) if !nega => narrow(x, s, p),
                _ => fold(x, v, p, nega, k),
            };
            let d = x.len();
            let at = if nega { d..2 * d } else { 0..d };
            let f = f.map(|f| &f[at]);
            let fwd = if nega { k.forward_nega } else { k.forward };
            let inv = if nega { k.inverse_nega } else { k.inverse };
            match f {
                Some(f) if ptr::eq(a, b) => x.copy_from_slice(f),
                _ => {
                    load(x, a, sa);
                    fwd(x, p, tw);
                }
            }
            if ptr::eq(a, b) {
                (k.square)(x, p);
            } else if let Some(f) = f {
                (k.pointwise)(x, f, p);
            } else {
                let y = &mut tmp[..d];
                load(y, b, sb);
                fwd(y, p, tw);
                (k.pointwise)(x, y, p);
            }
            inv(x, p, tw);
        };
        let mut rest = &mut *r;
        for &m in plan.nega() {
            let x;
            (x, rest) = rest.split_at_mut(m);
            product(x, true);
        }
        product(rest, false);
        match *plan.nega() {
            [m] => (k.pair)(r, m, p),
            ref nega => crt(r, nega, p, k),
        }
    }
    let (r1, rest) = r.split_at_mut(width);
    let (r2, r3) = rest.split_at_mut(width);
    // `2 out.len() <= width`, a multiple of 8.
    let len = (2 * out.len()).next_multiple_of(4);
    (k.garner)([&mut r1[..len], &mut r2[..len], &mut r3[..len]]);
    crt::carry(out, [r1, r2, r3]);
}

/// Writes the coefficients of `limbs` to `dst`, in `(-q, q)`: modulo `x^d + 1` (`nega`)
/// or modulo `x^d - 1`, for `d = dst.len()`, which is even.
fn fold(dst: &mut [i32], limbs: &[u64], p: Prime, nega: bool, k: &Kernels) {
    let half = dst.len() / 2;
    let (head, tail) = limbs.split_at(limbs.len().min(half));
    (k.load)(dst, head, p);
    // Block `i + 1` is multiplied by `x^(d (i + 1))`: `(-1)^(i + 1)` modulo `x^d + 1`.
    for (i, blk) in tail.chunks(half).enumerate() {
        (k.load_add)(dst, blk, p, nega && i % 2 == 0);
    }
}

/// Operands of at most this many blocks are folded per prime ([`fold`]). A [`narrow`] pass
/// takes about five times the instructions per coefficient of a `load_add` pass (NEON:
/// LLVM multiplies its 64-bit lanes in scalar registers), more than a few calls cost:
/// summing from two blocks made the 144 KiB encode 2% slower on the M5 Pro, where most
/// cyclic rests have 2 to 5.
const SUMS_BLOCKS: usize = 8;

#[inline]
fn needs_sums(cyc: usize, limbs: &[u64]) -> bool {
    limbs.len() > SUMS_BLOCKS * (cyc / 2)
}

/// Maximum limbs `pieces` can carve out for [`sums`] buffers on `plan`: each operand
/// triggers `sums` only when `limbs.len() > SUMS_BLOCKS * (cyc / 2)`, so at most one
/// triggers when `width <= 2 * SUMS_BLOCKS * cyc` and neither when `width <= SUMS_BLOCKS * cyc`.
#[inline]
fn pieces_sums_limbs(plan: &Plan) -> usize {
    let one = SUMS_BLOCKS * plan.cyc;
    if plan.width() > 2 * one {
        2 * plan.cyc
    } else if plan.width() > one {
        plan.cyc
    } else {
        0
    }
}

/// The coefficients of `limbs` modulo `x^d - 1`, for `d = s.len()`, which is even, summed
/// exactly in `s`: each sum is below `2^32` times the number of blocks of `d`. `None` if
/// `limbs` spans at most [`SUMS_BLOCKS`] blocks.
fn sums<'s>(s: &'s mut [u64], limbs: &[u64]) -> Option<&'s [u64]> {
    let half = s.len() / 2;
    if limbs.len() <= SUMS_BLOCKS * half {
        return None;
    }
    s.fill(0);
    for blk in limbs.chunks(half) {
        for (s, &l) in s.as_chunks_mut::<2>().0.iter_mut().zip(blk) {
            s[0] += l & 0xFFFF_FFFF;
            s[1] += l >> 32;
        }
    }
    Some(s)
}

/// `dst[i] = s[i] mod q`, in `(-q, q)`. Requires `s[i] < 2^63`.
fn narrow(dst: &mut [i32], s: &[u64], p: Prime) {
    // `2^64 mod q` in Montgomery form: `mont(h, w, wq) = h 2^32 mod q`.
    let w = p.to_mont(p.r32 as u32);
    let wq = p.wq(w);
    for (d, &x) in dst.iter_mut().zip(s) {
        // `x = h 2^32 + l` with `h < 2^31`: `mont` gives below `0.75 q` and `load_one` at
        // most `q / 2 + 32`, so the sum is below `2^31`.
        *d = p.reduce(p.mont((x >> 32) as i32, w, wq) + portable::load_one(x as u32, p));
    }
}

/// Polynomial CRT, in place: `r` holds `c mod (x^m + 1)` for each `m` in `nega`, in that
/// order, then `c mod (x^n - 1)` for the rest, all in `(-q, q)`, where `nega` is
/// descending and `n` is below its last entry. `c` has degree below `r.len()`; on
/// return `r` holds it.
///
/// With `m` the first length and `d = r.len() - m < m`, write `c = lo + x^d mid +
/// x^m hi`, with `d` coefficients in `lo` and in `hi`. Modulo `x^m + 1` it is `lo - hi`,
/// then `mid`. Modulo each later piece `x^m = 1`, so it is `lo + hi + x^d mid`.
/// Subtracting `x^d mid` from the later residues leaves those of `lo + hi`, which the
/// recursion rebuilds in `r[m..]`. Then `lo` and `hi` are half its sum with and
/// difference from `lo - hi`.
fn crt(r: &mut [i32], nega: &[usize], p: Prime, k: &Kernels) {
    let Some((&m, later)) = nega.split_first() else {
        return;
    };
    let d = r.len() - m;
    let (e, rest) = r.split_at_mut(m);
    let (lo, mid) = e.split_at_mut(d);
    let mut tail = &mut *rest;
    for &n in later {
        let x;
        (x, tail) = tail.split_at_mut(n);
        (k.fold_sub)(x, mid, d, true, p);
    }
    (k.fold_sub)(tail, mid, d, false, p);
    crt(rest, later, p, k);
    (k.halves)(lo, rest, p);
}

/// The scratch limbs from the first 64-byte boundary, at most 7 limbs in, as twice as
/// many `i32`s: vector loads and stores that cross a cache line are slower.
fn as_i32(s: &mut [u64]) -> &mut [i32] {
    let skip = s.as_ptr().align_offset(64);
    let s = if skip < 8 && skip <= s.len() {
        &mut s[skip..]
    } else {
        s
    };
    // SAFETY: `u64` is at least as aligned as `i32`, the new slice covers the same
    // bytes, every bit pattern is a valid `i32`, and the borrow of `s` moves into it.
    unsafe { core::slice::from_raw_parts_mut(s.as_mut_ptr().cast(), 2 * s.len()) }
}

/// Shared view matching [`as_i32`]'s alignment offset for the same backing slice.
fn as_i32_ref(s: &[u64]) -> &[i32] {
    let skip = s.as_ptr().align_offset(64);
    let s = if skip < 8 && skip <= s.len() {
        &s[skip..]
    } else {
        s
    };
    // SAFETY: `u64` is at least as aligned as `i32`, the new slice covers the same
    // bytes, and every bit pattern is a valid `i32`.
    unsafe { core::slice::from_raw_parts(s.as_ptr().cast(), 2 * s.len()) }
}

#[cfg(test)]
mod tests {
    use super::internals::{
        cached::decode_ntt_cached, decode_ntt_portable, decode_ntt_with, owned::decode_ntt,
    };
    use super::*;
    use crate::dc::min_digits;
    use crate::encode::Leaves;
    use crate::tests::{Decode, decode_vec, random_string};
    use crate::{dc, encode};
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    /// An [`Ntt`] with per-call tables and the thresholds for CPUs without the IFMA leaf,
    /// which the shapes in the tests below are chosen around.
    fn scalar_ntt(kernels: Kernels) -> Ntt {
        let (threshold, prepared_threshold) = (THRESHOLD, PREPARED_THRESHOLD);
        Ntt {
            threshold,
            prepared_threshold,
            ..Ntt::new_owned(kernels)
        }
    }

    /// [`mul_with`] against Karatsuba, with exactly `scratch_len` garbage-filled scratch.
    fn check(a: &[u64], b: &[u64], t: &Tables, k: &Kernels, threshold: usize) {
        let mut want = vec![0; a.len() + b.len()];
        mul::mul(
            &mut want,
            a,
            b,
            &mut vec![0; mul::scratch_len(a.len().max(b.len()))],
        );
        let mut got = vec![0xA5A5_A5A5_A5A5_A5A5; a.len() + b.len()];
        let mut scratch = vec![0x5A5A_5A5A_5A5A_5A5A; scratch_len(a.len().max(b.len()))];
        mul_with(&mut got, a, b, &mut scratch, t, k, threshold);
        assert!(
            got == want,
            "{} x {} limbs, tables 2^{}",
            a.len(),
            b.len(),
            t.log
        );
    }

    /// Random, all-ones (the largest coefficients) and zero operands.
    fn operands(rng: &mut Xoshiro256PlusPlus, na: usize, nb: usize) -> [(Vec<u64>, Vec<u64>); 3] {
        let random = |rng: &mut Xoshiro256PlusPlus, n| (0..n).map(|_| rng.next_u64()).collect();
        [
            (random(rng, na), random(rng, nb)),
            (vec![u64::MAX; na], vec![u64::MAX; nb]),
            (vec![0; na], random(rng, nb)),
        ]
    }

    /// Every small shape, all through transforms. Squares pass one slice twice.
    fn small_shapes(k: &Kernels) {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(30);
        let t = Tables::new(8);
        for na in 1..=64 {
            for nb in 1..=64 {
                for (a, b) in operands(&mut rng, na, nb) {
                    check(&a, &b, &t, k, 1);
                    if na == nb {
                        check(&a, &a, &t, k, 1);
                    }
                }
            }
        }
    }

    /// Shapes around the threshold, powers of two and unbalanced products, and the
    /// squares of each operand (one slice twice).
    fn large_shapes(k: &Kernels) {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(31);
        let t = Tables::new(14);
        let square = [127, 128, 129, 255, 256, 257, 1000, 1023, 1024, 1025];
        let shapes = square.map(|n| (n, n)).into_iter().chain([
            (1, 1000),
            (7, 5000),
            (300, 700),
            (400, 700),
            (128, 4095),
            (2047, 2049),
            // Three pieces, with the longer operand wrapping modulo the first.
            (150, 290),
            (300, 590),
            // Cyclic rests of 16 and 64 coefficients that both operands span many times.
            (1020, 1034),
            (1100, 2000),
        ]);
        for (na, nb) in shapes {
            for (a, b) in operands(&mut rng, na, nb) {
                check(&a, &b, &t, k, THRESHOLD);
                check(&b, &a, &t, k, 1);
                check(&a, &a, &t, k, 1);
                check(&b, &b, &t, k, 1);
            }
        }
    }

    #[test]
    fn small_shapes_portable() {
        small_shapes(&Kernels::portable());
    }

    #[test]
    fn large_shapes_portable() {
        large_shapes(&Kernels::portable());
    }

    #[test]
    fn small_shapes_best() {
        small_shapes(&Kernels::best());
    }

    #[test]
    fn large_shapes_best() {
        large_shapes(&Kernels::best());
    }

    /// Tables smaller than the products force the split path, recursively, for products
    /// and squares.
    #[test]
    fn split_matches_karatsuba() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(32);
        let t = Tables::new(5);
        for (na, nb) in [(5, 12), (9, 9), (16, 17), (40, 60), (100, 101), (33, 300)] {
            for (a, b) in operands(&mut rng, na, nb) {
                check(&a, &b, &t, &Kernels::portable(), 1);
                check(&a, &a, &t, &Kernels::portable(), 1);
                check(&b, &b, &t, &Kernels::portable(), 1);
            }
        }
    }

    /// Tables capped below the longest product send a real decode through [`split`], as
    /// decodes above about 16 MiB do with `MAX_LOG`.
    #[test]
    fn decode_through_split() {
        let s = random_string(&mut Xoshiro256PlusPlus::seed_from_u64(38), 100_001);
        let mut ntt = Ntt {
            max_log: 10,
            ..scalar_ntt(Kernels::best())
        };
        let mut out = vec![0; s.len()];
        let n = dc::decode_with(s.as_bytes(), &mut out, &mut ntt).unwrap();
        assert_eq!(Ok(out[..n].to_vec()), decode_vec(crate::dc::decode, &s));
    }

    /// The threshold path hands the scratch to Karatsuba.
    #[test]
    fn scratch_covers_karatsuba() {
        for n in 0..100_000 {
            assert!(scratch_len(n) >= mul::scratch_len(n), "n {n}");
        }
    }

    #[test]
    fn scratch_budget_and_plan_bounds() {
        assert!(scratch_len(1 << 18) * 8 <= 16 * 1024 * 1024 + 1024);
        assert!(scratch_len(286_720) <= 2_424_960);
        let mut prefix = 0;
        for len in 1..=1 << (MAX_LOG - 1) {
            let plan = Plan::new(len);
            let needed = if plan.nega().is_empty() {
                2 * plan.cyc + 7
            } else {
                pieces_sums_limbs(&plan) + (3 * plan.width() + plan.nega[0]) / 2 + 7
            };
            prefix = prefix.max(needed);
            let n = len.div_ceil(2);
            assert!(prefix <= scratch_len(n), "product {len}, scratch {prefix}");
            assert!(n / 2 + scratch_len(n / 2) <= scratch_len(n));
            if n >= 2 {
                assert!(2 * (n / 2) + scratch_len(n / 2) <= scratch_len(n));
            }
            if n >= 9 {
                assert!(n + 1 + scratch_len(n.div_ceil(2)) <= scratch_len(n));
            }
        }
    }

    #[test]
    fn prepared_scratch_preserves_fallback_and_reduces_large_budget() {
        let mut ntt = Ntt::new(Kernels::portable());
        for n in [0, 1, 257, 286_720, 1 << (MAX_LOG - 2)] {
            assert_eq!(ntt.scratch_len(n), scratch_len(n));
        }
        for log in 19..=MAX_LOG {
            let cap = 1usize << (log - 2);
            ntt.prepare(2 * cap);
            assert_eq!(ntt.log, Some(log));
            let n = cap + cap / 8;
            assert!(ntt.scratch_len(n) < scratch_len(n));
            assert!(n / 2 + ntt.scratch_len(n / 2) <= ntt.scratch_len(n));
        }
    }

    #[test]
    fn capped_scratch_matches_complete_envelope() {
        let end = if cfg!(miri) { 128 } else { 1 << (MAX_LOG - 2) };
        let linear_limit = (usize::MAX - 128) / 12;
        for log in 5..=MAX_LOG {
            let cap = 1usize << (log - 2);
            let check = |n: usize| {
                let ordinary = scratch_len(n);
                let envelope = scratch_len(n.min(cap))
                    .max(n + 1 + scratch_len(n.div_ceil(2)))
                    .max(mul::scratch_len(n));
                assert_eq!(
                    capped_scratch_len(n, log),
                    ordinary.min(envelope),
                    "n {n}, log {log}"
                );
            };
            for n in 0..=end {
                check(n);
            }
            for n in [
                cap - 1,
                cap,
                cap + 1,
                2 * cap - 1,
                2 * cap,
                2 * cap + 1,
                1 << MAX_LOG,
                linear_limit / 2,
                linear_limit - 1,
                linear_limit,
            ] {
                check(n);
            }
        }
    }

    #[test]
    fn capped_scratch_covers_split_products() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(39);
        for log in 5..=10 {
            let cap = 1usize << (log - 2);
            let mut ntt = scalar_ntt(Kernels::portable());
            ntt.threshold = 1;
            ntt.prepared_threshold = 1;
            ntt.max_log = log;
            ntt.prepare(2 * cap);
            for n in 1..=4 * cap {
                let budget = scratch_len(n).min(capped_scratch_len(n, log));
                assert!(ntt.scratch_len(n) >= budget);
                assert!(budget >= mul::scratch_len(n));
                let child = |n| scratch_len(n).min(capped_scratch_len(n, log));
                assert!(n / 2 + child(n / 2) <= budget);
                if n >= 9 {
                    assert!(n + 1 + child(n.div_ceil(2)) <= budget);
                }
            }
            for nb in [cap - 1, cap, cap + 1, 2 * cap - 1, 2 * cap + 1, 4 * cap - 1] {
                for na in [nb / 3, nb.div_ceil(2), nb - 1, nb] {
                    let a: Vec<_> = (0..na).map(|_| rng.next_u64()).collect();
                    let b: Vec<_> = (0..nb).map(|_| rng.next_u64()).collect();
                    for (a, b) in [(&a[..], &b[..]), (&b[..], &b[..])] {
                        let (na, nb) = (a.len(), b.len());
                        let mut want = vec![0; na + nb];
                        mul::mul(&mut want, a, b, &mut vec![0; mul::scratch_len(nb)]);
                        let mut got = vec![0; want.len()];
                        // Exercise the reduced envelope even with cache-enabled owned tables.
                        let budget = scratch_len(nb).min(capped_scratch_len(nb, log));
                        let mut scratch = vec![0x5a5a5a5a5a5a5a5a; budget + 8];
                        for skip in 0..8 {
                            ntt.mul(&mut got, a, b, &mut scratch[skip..][..budget]);
                            assert_eq!(got, want, "log {log}, a {na}, b {nb}");
                            assert_eq!(scratch[skip + budget], 0x5a5a5a5a5a5a5a5a);
                            if na + nb <= 2 * cap {
                                ntt.prepare_power(0, b, na + nb);
                                assert!(ntt.powers[0].is_some());
                                got.fill(0);
                                ntt.mul_power(&mut got, a, 0, b, &mut scratch[skip..][..budget]);
                                assert_eq!(got, want, "prepared log {log}, a {na}, b {nb}");
                                assert_eq!(scratch[skip + budget], 0x5a5a5a5a5a5a5a5a);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn no_tables_below_transform_thresholds() {
        let input = vec![0xA5; 8192];
        let mut encoded = vec![0; crate::encode::max_encoded_len(input.len())];
        let len = crate::encode_malachite(&input, &mut encoded).unwrap();
        let text = core::str::from_utf8(&encoded[..len]).unwrap();
        for cached in [false, true] {
            let mut ntt = Ntt {
                threshold: usize::MAX,
                prepared_threshold: usize::MAX,
                ..Ntt::with_cache(cached, Kernels::best())
            };
            let mut out = vec![0; input.len()];
            assert_eq!(
                dc::decode_with(text.as_bytes(), &mut out, &mut ntt),
                Ok(input.len())
            );
            assert_eq!(out, input);
            assert!(ntt.owned.is_none(), "decode cached={cached}");
            #[cfg(feature = "cache")]
            assert!(ntt.shared.is_none(), "decode cached={cached}");

            let mut ntt = Ntt {
                threshold: usize::MAX,
                prepared_threshold: usize::MAX,
                ..Ntt::with_cache(cached, Kernels::best())
            };
            let mut out = vec![0; encoded.len()];
            assert_eq!(
                encode::encode_tuned(&input, &mut out, &mut ntt, 0, 32, Leaves::Horner),
                Ok(len)
            );
            assert_eq!(out[..len], encoded[..len]);
            assert!(ntt.owned.is_none(), "encode cached={cached}");
            #[cfg(feature = "cache")]
            assert!(ntt.shared.is_none(), "encode cached={cached}");
        }
    }

    #[test]
    fn reused_multiplier_grows_tables() {
        let mut ntt = scalar_ntt(Kernels::best());
        for len in [6000, 30_000] {
            let input = "z".repeat(len);
            let want = decode_vec(crate::decode_malachite, &input).unwrap();
            let mut out = vec![0; want.len()];
            assert_eq!(
                dc::decode_with(input.as_bytes(), &mut out, &mut ntt),
                Ok(want.len())
            );
            assert_eq!(out, want);
        }
    }

    /// Exactly `scratch_len` limbs serve at any alignment, and [`as_i32`] aligns them:
    /// one transform of 8 points and one of 512, two pieces and three.
    #[test]
    fn scratch_at_any_alignment() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(42);
        let (t, k) = (Tables::new(12), Kernels::best());
        for n in [1, 34, 128, 129, 200, 321] {
            let (a, b) = operands(&mut rng, n, n)[0].clone();
            let mut want = vec![0; 2 * n];
            mul::mul(&mut want, &a, &b, &mut vec![0; mul::scratch_len(n)]);
            let mut scratch = vec![0x5A5A_5A5A_5A5A_5A5A; scratch_len(n) + 7];
            for skip in 0..8 {
                let s = &mut scratch[skip..][..scratch_len(n)];
                if align_of::<u64>() >= 8 {
                    assert_eq!(as_i32(s).as_ptr().addr() % 64, 0);
                }
                let mut got = vec![0; 2 * n];
                mul_with(&mut got, &a, &b, s, &t, &k, 1);
                assert!(got == want, "{n} limbs, scratch {skip} limbs in");
            }
        }
    }

    /// On targets where `align_of::<u64>() == 4` (such as `i686`), a `&mut [u64]` can
    /// start at a `4 mod 8` address that cannot reach a 64-byte boundary in `u64` steps.
    /// [`as_i32`] keeps the full slice without dropping limbs or panicking, and
    /// [`mul_with`] still produces the exact product.
    #[test]
    fn scratch_at_four_byte_alignment() {
        #[repr(C, align(8))]
        struct Offset<const N: usize> {
            _pad: u32,
            limbs: [u64; N],
        }

        // Short slice (< 7 limbs): must never panic at any offset.
        let mut small = Offset {
            _pad: 0,
            limbs: [0x5A5A_5A5A_5A5A_5A5A; 16],
        };
        for skip in 0..8 {
            let s = &mut small.limbs[skip..][..3];
            let addr = s.as_ptr().addr();
            let got = as_i32(s);
            assert_eq!(got.as_ptr().addr() % 4, 0);
            if align_of::<u64>() == 4 {
                assert_eq!(addr % 8, 4);
                assert_eq!(got.len(), 6);
            }
        }

        let mut rng = Xoshiro256PlusPlus::seed_from_u64(43);
        let (t, k) = (Tables::new(12), Kernels::best());
        for n in [34, 129] {
            let len = scratch_len(n);
            let (a, b) = operands(&mut rng, n, n)[0].clone();
            let mut want = vec![0; 2 * n];
            mul::mul(&mut want, &a, &b, &mut vec![0; mul::scratch_len(n)]);
            let mut scratch = alloc::boxed::Box::new(Offset {
                _pad: 0,
                limbs: [0x5A5A_5A5A_5A5A_5A5A; 2048],
            });
            assert!(len + 7 <= scratch.limbs.len());
            for skip in 0..8 {
                let s = &mut scratch.limbs[skip..][..len];
                let addr = s.as_ptr().addr();
                let i32s = as_i32(s);
                if align_of::<u64>() == 4 {
                    assert_eq!(addr % 8, 4);
                    assert_eq!(i32s.len(), 2 * len);
                    assert_eq!(i32s.as_ptr().addr() % 8, 4);
                } else {
                    assert_eq!(i32s.as_ptr().addr() % 64, 0);
                }
                let mut got = vec![0; 2 * n];
                mul_with(&mut got, &a, &b, s, &t, &k, 1);
                assert!(got == want, "{n} limbs, offset scratch {skip} limbs in");
            }
        }
    }

    /// One cyclic transform of `b` holds, mod q, every piece transform a [`Plan`] of at
    /// most its length takes from `b`: `[0, d)` is the one modulo `x^d - 1` and `[d, 2 d)`
    /// the twisted one modulo `x^d + 1`. [`Prepared`] relies on this.
    #[test]
    fn pieces_are_slices_of_one_transform() {
        use crate::ntt::tables::tests::modq;
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(39);
        let (t, k) = (Tables::new(12), Kernels::portable());
        for (p, tw) in PRIMES.into_iter().zip(&t.tw) {
            let reduced = |x: &[i32]| x.iter().map(|&v| modq(v as i128, p.q)).collect::<Vec<_>>();
            for n in (4..=12).map(|log| 1 << log) {
                for len in [n / 8, n / 3, n / 2] {
                    let b: Vec<u64> = (0..len).map(|_| rng.next_u64()).collect();
                    let mut full = vec![0; n];
                    (k.load)(&mut full, &b, p);
                    (k.forward)(&mut full, p, tw);
                    let pieces = (3..n.ilog2()).map(|log| 1 << log);
                    for (d, nega) in pieces.flat_map(|d| [(d, true), (d, false)]) {
                        let mut x = vec![0; d];
                        fold(&mut x, &b, p, nega, &k);
                        if nega {
                            (k.forward_nega)(&mut x, p, tw);
                        } else {
                            (k.forward)(&mut x, p, tw);
                        }
                        let at = if nega { d } else { 0 };
                        let msg = format!("n {n}, {len} limbs, d {d}, negacyclic {nega}");
                        assert_eq!(reduced(&full[at..at + d]), reduced(&x), "{msg}");
                    }
                }
            }
        }
    }

    /// [`sums`] then [`narrow`] against [`fold`] modulo `x^d - 1`, for each prime: operands
    /// from just over [`SUMS_BLOCKS`] blocks of `d` coefficients to thousands, ending
    /// inside a block or at its end, random and all-ones (the largest sums). Values in
    /// `(-q, q)`.
    #[test]
    fn sums_match_fold() {
        use crate::ntt::tables::tests::modq;
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(43);
        let k = Kernels::portable();
        let reduced = |x: &[i32], q| x.iter().map(|&v| modq(v as i128, q)).collect::<Vec<_>>();
        for d in [8, 16, 64, 256] {
            let short = vec![u64::MAX; SUMS_BLOCKS * d / 2];
            assert!(sums(&mut vec![0; d], &short).is_none(), "d {d}");
            for len in [SUMS_BLOCKS * d / 2 + 1, (SUMS_BLOCKS + 2) * d / 2, 20_001] {
                let random: Vec<u64> = (0..len).map(|_| rng.next_u64()).collect();
                for a in [random, vec![u64::MAX; len]] {
                    let mut s = vec![0; d];
                    let s = sums(&mut s, &a).unwrap();
                    for p in PRIMES {
                        let (mut got, mut want) = (vec![0; d], vec![0; d]);
                        narrow(&mut got, s, p);
                        fold(&mut want, &a, p, false, &k);
                        assert_eq!(
                            reduced(&got, p.q),
                            reduced(&want, p.q),
                            "d {d}, {len} limbs"
                        );
                        assert!(got.iter().all(|v| v.abs() < p.q), "d {d}, {len} limbs");
                    }
                }
            }
        }
    }

    /// [`narrow`] at the ends of its range, `[0, 2^63)`.
    #[test]
    fn narrow_extremes() {
        use crate::ntt::tables::tests::modq;
        let s = [
            0,
            1,
            u32::MAX as u64,
            1 << 32,
            (1 << 63) - (1 << 32),
            (1 << 63) - 1,
        ];
        for p in PRIMES {
            let mut got = [0; 6];
            narrow(&mut got, &s, p);
            for (&g, &x) in got.iter().zip(&s) {
                assert_eq!(modq(g as i128, p.q), modq(x as i128, p.q), "{x}");
                assert!(g.abs() < p.q, "{x}");
            }
        }
    }

    /// [`Multiplier::prepare_power`] then [`Multiplier::mul_power`] against Karatsuba,
    /// with exactly `scratch_len` garbage-filled scratch.
    fn check_power(ntt: &mut Ntt, i: usize, a: &[u64], b: &[u64], len: usize) {
        let mut want = vec![0; a.len() + b.len()];
        mul::mul(
            &mut want,
            a,
            b,
            &mut vec![0; mul::scratch_len(a.len().max(b.len()))],
        );
        ntt.prepare_power(i, b, len);
        let mut got = vec![0xA5A5_A5A5_A5A5_A5A5; a.len() + b.len()];
        let mut scratch = vec![0x5A5A_5A5A_5A5A_5A5A; scratch_len(a.len().max(b.len()))];
        ntt.mul_power(&mut got, a, i, b, &mut scratch);
        assert!(got == want, "{} x {} limbs, len {len}", a.len(), b.len());
    }

    /// The inverse transform at the largest input magnitudes, for odd and even `log2(n)`:
    /// no `i32` overflow (the dev profile checks the portable kernels), outputs in
    /// `(-q, q)`, and `forward(inverse(x)) = n x mod q`.
    #[test]
    fn inverse_extremes() {
        use crate::ntt::tables::tests::modq;
        let t = Tables::new(14);
        for k in [Kernels::portable(), Kernels::best()] {
            for (p, tw) in PRIMES.into_iter().zip(&t.tw) {
                let m = p.q - 1;
                for n in (3..=14).map(|log| 1 << log) {
                    let mixed: Vec<i32> = (0..n).map(|i| if i % 3 == 0 { m } else { -m }).collect();
                    for x in [vec![m; n], vec![-m; n], mixed] {
                        let mut a = x.clone();
                        (k.forward)(&mut a, p, tw);
                        assert!(a.iter().all(|v| v.abs() < p.q), "n {n}");
                        (k.inverse)(&mut a, p, tw);
                        assert!(a.iter().all(|v| v.abs() < p.q), "n {n}");
                        for (&got, &x) in a.iter().zip(&x) {
                            let want = modq(x as i128 * n as i128, p.q);
                            assert_eq!(modq(got as i128, p.q), want, "n {n}");
                        }
                        if n < 1 << 14 {
                            let mut a = x.clone();
                            (k.forward_nega)(&mut a, p, tw);
                            assert!(a.iter().all(|v| v.abs() < p.q), "nega n {n}");
                            (k.inverse_nega)(&mut a, p, tw);
                            assert!(a.iter().all(|v| v.abs() < p.q), "nega n {n}");
                            for (&got, &x) in a.iter().zip(&x) {
                                let want = modq(x as i128 * n as i128, p.q);
                                assert_eq!(modq(got as i128, p.q), want, "nega n {n}");
                            }
                        }
                    }
                }
            }
        }
    }

    /// Products with a prepared power transform only `a`: one forward transform per piece
    /// and prime, for one cyclic transform, two pieces and three.
    #[test]
    fn prepared_powers_skip_transforms() {
        use core::cell::Cell;
        thread_local!(static FORWARDS: Cell<usize> = const { Cell::new(0) });
        let counting = Kernels {
            forward: |a, p, t| {
                FORWARDS.with(|c| c.set(c.get() + 1));
                portable::forward(a, p, t)
            },
            forward_nega: |a, p, t| {
                FORWARDS.with(|c| c.set(c.get() + 1));
                portable::forward_nega(a, p, t)
            },
            ..Kernels::portable()
        };
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(41);
        let mut ntt = scalar_ntt(counting);
        ntt.prepare(4000);
        let shapes = [
            (1031, 858, 1889, 1),
            (600, 500, 4000, 2),
            (800, 900, 2000, 3),
        ];
        for (i, (na, nb, len, pieces)) in shapes.into_iter().enumerate() {
            let (a, b) = operands(&mut rng, na, nb)[0].clone();
            ntt.prepare_power(i, &b, len);
            FORWARDS.with(|c| c.set(0));
            let mut out = vec![0; na + nb];
            ntt.mul_power(&mut out, &a, i, &b, &mut vec![0; scratch_len(na.max(nb))]);
            assert_eq!(FORWARDS.with(Cell::get), 3 * pieces, "{na} x {nb} limbs");
        }
        // Squares of a prepared power take no forward transform: one cyclic transform,
        // two pieces and three.
        for (i, n) in [128, 129, 200].into_iter().enumerate() {
            let b: Vec<u64> = (0..n).map(|_| rng.next_u64()).collect();
            ntt.prepare_power(shapes.len() + i, &b, 2 * n);
            FORWARDS.with(|c| c.set(0));
            let mut out = vec![0; 2 * n];
            let slot = shapes.len() + i;
            ntt.mul_power(&mut out, &b, slot, &b, &mut vec![0; scratch_len(n)]);
            assert_eq!(FORWARDS.with(Cell::get), 0, "{n} limbs");
            let mut want = vec![0; 2 * n];
            mul::mul(&mut want, &b, &b, &mut vec![0; mul::scratch_len(n)]);
            assert_eq!(out, want, "{n} limbs");
        }
        let slots = ntt.powers.len();
        ntt.prepared_threshold = usize::MAX;
        ntt.prepare_power(1, &[], 0);
        assert!(
            ntt.powers[1].is_none(),
            "skipping must clear an existing spectrum"
        );
        ntt.prepare_power(slots + 5, &[], 0);
        assert_eq!(ntt.powers.len(), slots, "skipped powers need no new slots");
    }

    /// Prepared powers: one cyclic transform as stored, a prefix of a longer one, one and
    /// two negacyclic pieces, operands wrapping modulo the cyclic piece, a power or an
    /// operand below the threshold, a `len` too short for the product, and an operand
    /// other than the prepared power. Each gives the exact product.
    #[test]
    fn prepared_powers_match_karatsuba() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(40);
        // (a, b, len), with `b <= len` as `dc` promises.
        let shapes = [
            // One 4096-point transform; then the prefix of an 8192-point one.
            (1031, 858, 1889),
            (1031, 858, 3778),
            // x^2048 + 1 and x^256 - 1, from a stored 8192-point transform.
            (600, 500, 4000),
            // x^2048 + 1, x^1024 + 1 and x^512 - 1.
            (800, 900, 2000),
            // x^4096 + 1 and x^512 - 1, with `b`, then `a`, wrapping modulo the latter.
            (2000, 300, 2300),
            (300, 2000, 4000),
            // Below the threshold, and a product too long for the stored transform.
            (5, 858, 1889),
            (130, 109, 239),
            (1500, 858, 1716),
        ];
        for kernels in [Kernels::portable(), Kernels::best()] {
            let mut ntt = scalar_ntt(kernels);
            ntt.prepare(4000);
            let mut i = 0;
            for (na, nb, len) in shapes {
                for (a, b) in operands(&mut rng, na, nb) {
                    check_power(&mut ntt, i, &a, &b, len);
                    i += 1;
                }
            }
            // An operand other than the prepared power, under its index.
            let (a, b, c) = (vec![u64::MAX; 1031], vec![u64::MAX; 858], vec![1; 858]);
            ntt.prepare_power(i, &b, 1889);
            let mut got = vec![0; a.len() + c.len()];
            ntt.mul_power(&mut got, &a, i, &c, &mut vec![0; scratch_len(a.len())]);
            let mut want = vec![0; a.len() + c.len()];
            mul::mul(&mut want, &a, &c, &mut vec![0; mul::scratch_len(a.len())]);
            assert!(got == want, "operand other than the prepared power");
        }
    }

    /// `mul_wrapped` and `mul_power_wrapped` against the full product folded modulo
    /// `β^L - 1`: operands shorter than, as long as and longer than `L` (folded first), a
    /// prepared `b` whose stored transform is longer than `2 L` points, both kernel sets.
    #[test]
    fn wrapped_matches_folded_product() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(42);
        // (L, a, b)
        let shapes = [
            (4, 1, 1),
            (4, 9, 3),
            (8, 8, 8),
            (64, 63, 2),
            (256, 300, 200),
            (512, 1100, 512),
            (2048, 2500, 1100),
            (2048, 1, 2048),
        ];
        // Some value in [0, β^L - 1]: both ends stand for zero.
        let canon = |mut v: Vec<u64>| {
            if v.iter().all(|&x| x == u64::MAX) {
                v.fill(0);
            }
            v
        };
        for kernels in [Kernels::portable(), Kernels::best()] {
            let mut ntt = scalar_ntt(kernels);
            ntt.prepare(8192);
            let mut i = 0;
            for (l, na, nb) in shapes {
                for (a, b) in operands(&mut rng, na, nb) {
                    let mut full = vec![0; na + nb];
                    mul::mul(
                        &mut full,
                        &a,
                        &b,
                        &mut vec![0; mul::scratch_len(na.max(nb))],
                    );
                    let mut want = vec![0; l];
                    mul::fold_wrapped(&mut want, &full);
                    let want = canon(want);
                    // Exactly `len` limbs, 8 bytes past a 64-byte boundary: [`as_i32`]
                    // skips 7 of them.
                    let len = ntt.wrapped_scratch_len(l, na.max(nb));
                    let mut buf = vec![0x5A5A_5A5A_5A5A_5A5A; len + 7];
                    let skip = 8usize.wrapping_sub(buf.as_ptr().addr()) % 64 / 8;
                    let s = &mut buf[skip..][..len];
                    let mut got = vec![0xA5A5_A5A5_A5A5_A5A5; l];
                    ntt.mul_wrapped(&mut got, &a, &b, s);
                    assert!(canon(got) == want, "{l}: {na} x {nb}");
                    // An 8192-point stored transform: its prefix serves 2 L points.
                    ntt.prepare_power(i, &b, 4096);
                    assert_eq!(
                        ntt.powers.get(i).is_some_and(Option::is_some),
                        nb >= ntt.prepared_threshold
                    );
                    let mut got = vec![0xA5A5_A5A5_A5A5_A5A5; l];
                    s.fill(0x5A5A_5A5A_5A5A_5A5A);
                    ntt.mul_power_wrapped(&mut got, &a, i, &b, s);
                    assert!(canon(got) == want, "{l}: {na} x {nb}, prepared");
                    i += 1;
                }
            }
        }
    }

    /// One slice twice never calls `pointwise`, and two equal slices never call
    /// `square`: through one transform, two pieces and three.
    #[test]
    fn squares_take_square_path() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(37);
        let t = Tables::new(14);
        let no_pointwise = Kernels {
            pointwise: |_, _, _| panic!("pointwise"),
            ..Kernels::best()
        };
        let no_square = Kernels {
            square: |_, _| panic!("square"),
            ..Kernels::best()
        };
        for (n, nega) in [(128, 0), (129, 1), (200, 2)] {
            assert_eq!(Plan::new(2 * n).nega().len(), nega);
            let a: Vec<u64> = (0..n).map(|_| rng.next_u64()).collect();
            check(&a, &a, &t, &no_pointwise, 1);
            check(&a, &a.clone(), &t, &no_square, 1);
        }
    }

    /// Large inputs, where bs58 is too slow to be the reference; `decode` (Karatsuba)
    /// is checked against bs58 and `decode_batched`. The thresholds of CPUs with and
    /// without the IFMA leaf are both checked on every CPU.
    #[test]
    fn decoders_match_karatsuba() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(33);
        let decoders: [(&str, Decode); 5] = [
            ("ntt", decode_ntt),
            ("ntt-cached", decode_ntt_cached),
            ("ntt-portable", decode_ntt_portable),
            ("scalar thresholds", |s, o| {
                decode_ntt_with(s, o, true, THRESHOLD, PREPARED_THRESHOLD)
            }),
            ("IFMA thresholds", |s, o| {
                decode_ntt_with(s, o, true, IFMA_THRESHOLD, IFMA_PREPARED_THRESHOLD)
            }),
        ];
        let t = min_digits();
        for len in [t + 1, 2 * t + 1, 10_000, 40_960, 100_001, 1_000_000] {
            // 58^len - 1 maximises carries.
            let max = "z".repeat(len);
            let min = format!("2{}", "1".repeat(len - 1));
            let zeros = format!("111{max}");
            for s in [random_string(&mut rng, len), max, min, zeros] {
                let want = decode_vec(crate::dc::decode, &s);
                for (name, f) in decoders {
                    assert!(decode_vec(f, &s) == want, "{name}, len {len}");
                }
            }
        }
    }

    /// `prepare` sizes the tables for the longest product a decode makes: never smaller,
    /// and at the benchmark sizes (32 KiB, 128 KiB, 1 MiB decoded) not larger. Uses
    /// per-call tables so the cache stays cold for `cached_tables_across_threads`.
    #[test]
    fn tables_fit_longest_product() {
        struct Recording {
            ntt: Ntt,
            prepared: u32,
            used: u32,
            /// Points of all prepared power transforms (each 3 primes × 4 bytes).
            power_points: usize,
        }

        impl Multiplier for Recording {
            fn prepare(&mut self, len: usize) {
                self.ntt.prepare(len);
                self.prepared = self.ntt.log.unwrap();
            }

            fn reserve_powers(&mut self, plans: &[(usize, usize)]) -> bool {
                self.ntt.reserve_powers(plans)
            }

            fn clear_powers(&mut self) {
                self.ntt.clear_powers();
            }

            fn scratch_len(&self, n: usize) -> usize {
                self.ntt.scratch_len(n)
            }

            fn mul(&mut self, out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
                self.used = self.used.max(log_len(a.len() + b.len()));
                self.ntt.mul(out, a, b, scratch);
            }

            // The power's transforms are for products of `len` limbs.
            fn prepare_power(&mut self, i: usize, b: &[u64], len: usize) {
                self.used = self.used.max(log_len(len));
                self.ntt.prepare_power(i, b, len);
                if let Some(Some(f)) = self.ntt.powers.get(i) {
                    self.power_points += 1 << f.log;
                }
            }

            fn mul_power(
                &mut self,
                out: &mut [u64],
                a: &[u64],
                i: usize,
                b: &[u64],
                s: &mut [u64],
            ) {
                self.used = self.used.max(log_len(a.len() + b.len()));
                self.ntt.mul_power(out, a, i, b, s);
            }
        }

        let mut rng = Xoshiro256PlusPlus::seed_from_u64(35);
        let chars = |bytes: usize| (8.0 * bytes as f64 / 58f64.log2()) as usize;
        let exact = [32 << 10, 128 << 10, 1 << 20].map(chars);
        let others = (0..24).map(|i| (5_200.0 * 1.25f64.powi(i)) as usize);
        for len in exact.into_iter().chain(others) {
            let s = random_string(&mut rng, len);
            let ntt = Ntt::new_owned(Kernels::best());
            let mut m = Recording {
                ntt,
                prepared: 0,
                used: 0,
                power_points: 0,
            };
            dc::decode_with(s.as_bytes(), &mut vec![0; len], &mut m).unwrap();
            assert!(m.prepared >= m.used, "len {len}: tables too small");
            // Prepared powers take less than 12 L bytes while the longest product
            // fits the tables.
            assert!(
                m.power_points < 1 << m.prepared,
                "len {len}: prepared powers too large"
            );
            if exact.contains(&len) {
                assert_eq!(m.prepared, m.used, "len {len}: tables too large");
            }
        }
    }

    /// Threads racing to use the largest cacheable table all get one correct table.
    #[cfg(feature = "cache")]
    #[test]
    fn cached_tables_across_threads() {
        const LOG: u32 = CACHE_MAX_LOG;
        let start = std::sync::Barrier::new(8);
        let got: Vec<&Tables> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        Tables::cached(LOG)
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(
            got.iter().all(|&t| core::ptr::eq(t, got[0])),
            "two tables built"
        );
        assert_eq!(got[0].log, LOG);
        for (g, w) in got[0].tw.iter().zip(&Tables::new(LOG).tw) {
            assert_eq!(g.lo(), w.lo());
            assert_eq!(g.hi(), w.hi());
        }
    }

    /// All-ones operands give the largest coefficients a 2^20-point transform can see.
    /// One slice twice squares; a copy takes the general path.
    #[test]
    fn large_all_ones() {
        let n = 1 << 18;
        assert_eq!(log_len(2 * n), 20);
        let (a, t) = (vec![u64::MAX; n], Tables::new(20));
        check(&a, &a, &t, &Kernels::portable(), THRESHOLD);
        check(&a, &a.clone(), &t, &Kernels::portable(), THRESHOLD);
    }

    /// Transforms of `2^MAX_LOG` points, the most the tables allow, on all-ones operands
    /// (the largest coefficients), for each kind of [`Plan`], as products and, for equal
    /// lengths, as squares. The closed form
    /// `(X^a - 1)(X^b - 1) = (X^(a+b) - 1) - (X^a - 1) - (X^b - 1)`, for `X = 2^64`,
    /// replaces a reference product. Takes seconds and about 1 GB, so it is ignored by
    /// default: run it with `cargo test -- --ignored`.
    #[test]
    #[ignore = "Exercises maximum-size transforms; run separately in the maximum_transform CI job"]
    fn largest_transforms() {
        let t = Tables::new(MAX_LOG);
        let m = 1 << 20;
        let shapes = [
            // One cyclic transform of 2^23 points, full.
            (2 * m, 2 * m),
            // x^(2^22) + 1, and x^64 - 1 or x^(2^21) - 1.
            (m, m + 4),
            (3 * m / 2, 3 * m / 2),
            // x^(2^22) + 1, x^(2^21) + 1 and a cyclic rest; then with `b` wrapping
            // modulo x^(2^22) + 1.
            (3 * m / 2, 3 * m / 2 + 4),
            (m + 1000, 2 * m + 1000),
            // One cyclic transform of 2^23 points, a tenth of it padding.
            (9 * m / 5, 9 * m / 5),
        ];
        for k in [Kernels::portable(), Kernels::best()] {
            for (na, nb) in shapes {
                assert_eq!(log_len(na + nb), MAX_LOG);
                let (a, b) = (vec![u64::MAX; na], vec![u64::MAX; nb]);
                let mut want = vec![u64::MAX; na + nb];
                let borrow = mul::sub_assign(&mut want, &a) | mul::sub_assign(&mut want, &b);
                assert!(!borrow);
                let mut got = vec![0; na + nb];
                let mut scratch = vec![0; scratch_len(nb)];
                mul_with(&mut got, &a, &b, &mut scratch, &t, &k, THRESHOLD);
                assert!(got == want, "{na} x {nb} limbs");
                if na == nb {
                    // One slice twice: the square path.
                    got.fill(0);
                    mul_with(&mut got, &a, &a, &mut scratch, &t, &k, THRESHOLD);
                    assert!(got == want, "{na} limbs squared");
                }
            }
        }
    }

    /// The same through [`pieces`]: two (`2^20 + 2^18` points) and three
    /// (`2^20 + 2^19 + 2^16`).
    #[test]
    fn large_all_ones_pieces() {
        let t = Tables::new(21);
        let shapes: [(usize, &[usize], usize); 2] = [
            (327_680, &[1 << 20], 1 << 18),
            (409_600, &[1 << 20, 1 << 19], 1 << 16),
        ];
        for (n, nega, cyc) in shapes {
            let plan = Plan::new(2 * n);
            assert_eq!((log_len(2 * n), plan.nega(), plan.cyc), (21, nega, cyc));
            let a = vec![u64::MAX; n];
            check(&a, &a, &t, &Kernels::best(), THRESHOLD);
            check(&a, &a.clone(), &t, &Kernels::best(), THRESHOLD);
        }
    }

    /// The pieces cover the product, are coprime and fit the tables, and pad little.
    #[test]
    fn plan_covers_product() {
        for len in 1..=1 << 14 {
            let (plan, l) = (Plan::new(len), 1 << log_len(len));
            let w = plan.width();
            assert!(
                w >= 2 * len && w <= l && (plan.nega().is_empty() || w < l),
                "len {len}"
            );
            // Descending powers of two, at least 8, the cyclic one last and smallest, and
            // at least 64 next to negacyclic ones.
            let mut all = plan.nega().to_vec();
            all.push(plan.cyc);
            assert!(
                all.iter().all(|&x| x.is_power_of_two() && x >= 8),
                "len {len}"
            );
            assert!(all.windows(2).all(|x| x[0] > x[1]), "len {len}");
            assert!(plan.nega().is_empty() || plan.cyc >= 64, "len {len}");
            assert!(plan.nega().iter().all(|&m| 2 * m <= l), "len {len}");
            // Rounding to three bits adds less than a quarter. Up to 128 limbs, which only
            // tests multiply by transforms, the 64-point rest can add more.
            let pieces = !plan.nega().is_empty() && len > 128;
            assert!(4 * w < 5 * (2 * len + 8) || !pieces, "len {len}");
        }
    }

    /// Products of every length from a few limbs below `2^k` and `1.5·2^k` limbs to 36
    /// above, and squares of half of each even length: every small cyclic piece, for two
    /// pieces and three, and the step from the smallest piece to the next.
    #[test]
    fn rests_around_powers_of_two() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(43);
        let (t, k) = (Tables::new(14), Kernels::best());
        for top in [128, 1024, 4096] {
            for len in (top - 4..=top + 36).chain(3 * top / 2 - 4..=3 * top / 2 + 36) {
                let na = len * 11 / 20;
                for (a, b) in &operands(&mut rng, na, len - na)[..2] {
                    check(a, b, &t, &k, 1);
                }
                if len % 2 == 0 {
                    for (a, _) in &operands(&mut rng, len / 2, 1)[..2] {
                        check(a, a, &t, &k, 1);
                    }
                }
            }
        }
    }

    /// [`crt`] against reducing random polynomials directly, for every shape of plan.
    #[test]
    fn crt_reconstructs_polynomial() {
        use crate::ntt::tables::tests::{modq, samples};
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(36);
        let shapes: [(&[usize], usize); 6] = [
            (&[16], 8),
            (&[64], 8),
            (&[64], 32),
            (&[1024], 256),
            (&[64, 32], 8),
            (&[1024, 128], 32),
        ];
        for k in [Kernels::portable(), Kernels::best()] {
            for (p, (nega, cyc)) in PRIMES.into_iter().flat_map(|p| shapes.map(|s| (p, s))) {
                let len = nega.iter().sum::<usize>() + cyc;
                let c = &samples(&mut rng, p.q, len)[..len];
                let mut r = vec![0i64; len];
                let mut at = 0;
                for &m in nega.iter().chain([&cyc]) {
                    for (i, &x) in c.iter().enumerate() {
                        let neg = at < len - cyc && (i / m) % 2 == 1;
                        r[at + i % m] += if neg { -x as i64 } else { x as i64 };
                    }
                    at += m;
                }
                let r: Vec<i32> = r.iter().map(|&x| (x % p.q as i64) as i32).collect();
                let mut got = r.clone();
                crt(&mut got, nega, p, &k);
                let mut all = vec![got];
                if let &[m] = nega {
                    let mut r = r.clone();
                    (k.pair)(&mut r, m, p);
                    all.push(r);
                }
                for got in all {
                    for (i, (&got, &want)) in got.iter().zip(c).enumerate() {
                        assert_eq!(
                            modq(got as i128, p.q),
                            modq(want as i128, p.q),
                            "{nega:?} {i}"
                        );
                        assert!(got.abs() < p.q);
                    }
                }
            }
        }
    }

    /// Checks every kernel in `k` bit-for-bit against [`Kernels::portable`].
    #[cfg(any(
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    pub(super) fn check_kernels_match_portable(k: &Kernels) {
        use crate::ntt::tables::tests::samples;
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(40);
        let tables = Tables::new(17);
        for (p, tw) in PRIMES.into_iter().zip(&tables.tw) {
            for log in 3..=16 {
                let n = 1 << log;
                let x = samples(&mut rng, p.q, n)[..n].to_vec();
                let y = samples(&mut rng, p.q, n)[..n].to_vec();
                let (mut a, mut b) = (x.clone(), x.clone());
                (k.forward)(&mut a, p, tw);
                portable::forward(&mut b, p, tw);
                assert_eq!(a, b, "forward, n {n}");
                let (mut a, mut b) = (x.clone(), x.clone());
                (k.forward_nega)(&mut a, p, tw);
                portable::forward_nega(&mut b, p, tw);
                assert_eq!(a, b, "forward_nega, n {n}");
                let (mut a, mut b) = (x.clone(), x.clone());
                (k.inverse)(&mut a, p, tw);
                portable::inverse(&mut b, p, tw);
                assert_eq!(a, b, "inverse, n {n}");
                let (mut a, mut b) = (x.clone(), x.clone());
                (k.inverse_nega)(&mut a, p, tw);
                portable::inverse_nega(&mut b, p, tw);
                assert_eq!(a, b, "inverse_nega, n {n}");
                let (mut a, mut b) = (x.clone(), x.clone());
                (k.pointwise)(&mut a, &y, p);
                portable::pointwise(&mut b, &y, p);
                assert_eq!(a, b, "pointwise, n {n}");
                let (mut a, mut b) = (x.clone(), x.clone());
                (k.square)(&mut a, p);
                portable::square(&mut b, p);
                assert_eq!(a, b, "square, n {n}");
            }
            for len in 0..=9 {
                let limbs: Vec<u64> = (0..len).map(|_| rng.next_u64()).chain([u64::MAX]).collect();
                let (mut a, mut b) = (vec![7; 2 * limbs.len() + 5], vec![9; 2 * limbs.len() + 5]);
                (k.load)(&mut a, &limbs, p);
                portable::load(&mut b, &limbs, p);
                assert_eq!(a, b, "load, {} limbs", limbs.len());
                let d = samples(&mut rng, p.q, a.len())[..a.len()].to_vec();
                for sub in [false, true] {
                    let (mut a, mut b) = (d.clone(), d.clone());
                    (k.load_add)(&mut a, &limbs, p, sub);
                    portable::load_add(&mut b, &limbs, p, sub);
                    assert_eq!(a, b, "load_add, {} limbs, sub {sub}", limbs.len());
                }
            }
            let n = 4096;
            let x = samples(&mut rng, p.q, n)[..n].to_vec();
            let y = samples(&mut rng, p.q, n)[..n].to_vec();
            let ((mut a, mut c), (mut b, mut d)) = ((x.clone(), y.clone()), (x.clone(), y.clone()));
            (k.halves)(&mut a, &mut c, p);
            portable::halves(&mut b, &mut d, p);
            assert_eq!((a, c), (b, d), "halves");
            for (m, n) in [(8, 4), (64, 8), (1024, 256), (2048, 8)] {
                let (mut a, mut b) = (x[..m + n].to_vec(), x[..m + n].to_vec());
                (k.pair)(&mut a, m, p);
                portable::pair(&mut b, m, p);
                assert_eq!(a, b, "pair, m {m}, n {n}");
            }
            for (d, start, len, neg) in [
                (8, 8, 8, true),
                (64, 72, 2000, true),
                (256, 96, 3000, false),
            ] {
                let (mut a, mut b) = (y[..d].to_vec(), y[..d].to_vec());
                (k.fold_sub)(&mut a, &x[..len], start, neg, p);
                portable::fold_sub(&mut b, &x[..len], start, neg, p);
                assert_eq!(a, b, "fold_sub, d {d}, start {start}");
            }
        }
        let n = 4096;
        let r: [Vec<i32>; 3] =
            core::array::from_fn(|i| samples(&mut rng, PRIMES[i].q, n)[..n].to_vec());
        let (mut a, mut b) = (r.clone(), r);
        let [a1, a2, a3] = &mut a;
        (k.garner)([a1, a2, a3]);
        let [b1, b2, b3] = &mut b;
        portable::garner([b1, b2, b3]);
        assert_eq!(a, b, "garner");
    }
}
