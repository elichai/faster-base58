//! Divide-and-conquer radix conversion: `value(hi) * BASE^e + value(lo)`, with balanced
//! splits. [`decode`] multiplies with Karatsuba; [`decode_with`] takes the multiplication.

#[cfg(any(test, feature = "__internals", kani))]
use crate::Error;
#[cfg(any(test, feature = "__internals", kani))]
use crate::common::split_zeros;
use crate::common::{BASE, CHUNK, DecodeError, UNROLL_PAIRED, all_valid, invalid};
use crate::{BufferTooSmall, mul};
use alloc::vec::Vec;

/// Leaves have at most this many chunks.
pub(crate) const LEAF: usize = 256;

/// Shorter leaves where products are cheap relative to the quadratic leaves. Against
/// 256, 128 took 0.89-0.98x the time for 4 KiB to 256 KiB decodes under V8 (scalar Wasm)
/// but 1.02-1.07x on M5; 384 and 512 took 1.1-1.4x under V8.
pub(crate) const WASM_LEAF: usize = 128;

/// [`LEAF`] when Karatsuba has the AVX-512 IFMA leaf. On Zen 5, 128 took 0.76-0.97x the
/// time of 256 for 4 KiB to 1 MiB decodes, and 64 a further 0.87-0.99x of 128; 160 and
/// 192 were 3-28% slower than 128.
pub(crate) const IFMA_LEAF: usize = 64;

/// The leaf size for this target and CPU.
fn max_leaf() -> usize {
    if mul::ifma_threshold() != 0 {
        IFMA_LEAF
    } else if cfg!(target_arch = "wasm32") {
        WASM_LEAF
    } else {
        LEAF
    }
}

/// Divide and conquer needs more significant digits than this, so that it splits at
/// least once. Automatic selection keeps [`crate::batched::decode_batched`] for longer
/// inputs too, up to per-target limits in `api.rs`.
pub(crate) fn min_digits() -> usize {
    max_leaf() * CHUNK
}

/// Like [`crate::batched::decode_batched`], but subquadratic for large inputs.
///
/// Makes one allocation, for the result, the power table and all scratch space.
///
/// # Errors
/// Returns [`Error::InvalidCharacter`] for a byte outside the alphabet, or
/// [`Error::BufferTooSmall`] if `output` cannot hold the decoded bytes.
#[cfg(any(test, feature = "__internals", kani))]
pub fn decode(input: &[u8], output: &mut [u8]) -> Result<usize, Error> {
    decode_with(input, output, &mut Karatsuba)
}

/// A multiplication for [`decode_with`].
pub trait Multiplier {
    /// Called once per decode, before any [`Multiplier::mul`]. No product will be longer
    /// than `len` limbs: `a.len() + b.len() <= len`.
    fn prepare(&mut self, _len: usize) {}

    /// Reserves capacity for upcoming [`Multiplier::prepare_power`] calls: each entry
    /// `(operand_limbs, product_len)` gives an upper bound on a power's length and its
    /// maximum product length. Returns `true` if any entry is expected to retain heap
    /// data that [`Multiplier::clear_powers`] can release before an unprepared root
    /// product.
    fn reserve_powers(&mut self, _plans: &[(usize, usize)]) -> bool {
        false
    }

    /// Limbs of caller-owned arena storage needed to hold prepared powers for `plans`
    /// `(operand_limbs, product_len)` without separate heap allocation. Returns `0` when
    /// no power will be prepared or the multiplier does not use a caller-owned arena.
    fn reserve_power_arena(&mut self, _plans: &[(usize, usize)]) -> usize {
        0
    }

    /// Like [`Multiplier::prepare_power`], storing any prepared data in `arena`.
    fn prepare_power_in(&mut self, i: usize, b: &[u64], len: usize, _arena: &mut [u64]) {
        self.prepare_power(i, b, len);
    }

    /// Like [`Multiplier::mul_power`], reading prepared data from `arena`.
    fn mul_power_in(
        &mut self,
        out: &mut [u64],
        a: &[u64],
        i: usize,
        b: &[u64],
        s: &mut [u64],
        _arena: &[u64],
    ) {
        self.mul_power(out, a, i, b, s);
    }

    /// Releases any prepared power data no longer needed (for example, before an
    /// unprepared root product).
    fn clear_powers(&mut self) {}
    /// Scratch limbs [`Multiplier::mul`] needs when no operand is longer than `n` limbs.
    /// `dc_scratch_len` computes the exact maximum down the power-of-two split chain, so
    /// any monotonically non-decreasing `scratch_len` is supported.
    fn scratch_len(&self, n: usize) -> usize;

    /// `out = a * b`. Requires `out.len() == a.len() + b.len()` and
    /// `scratch.len() >= scratch_len(max(a.len(), b.len()))`. `scratch` may hold anything.
    fn mul(&mut self, out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]);

    /// Power `i` of the table is `b`, and its products through [`Multiplier::mul_power`]
    /// will be at most `len >= b.len()` limbs long, so the multiplier may keep work on `b`
    /// for them. Called after [`Multiplier::prepare`] for each power but the last, in
    /// increasing `i`.
    fn prepare_power(&mut self, _i: usize, _b: &[u64], _len: usize) {}

    /// `out = a * b`, where `b` is power `i` of the table: the same slice that
    /// [`Multiplier::prepare_power`] got, if that power was prepared. Otherwise as
    /// [`Multiplier::mul`].
    fn mul_power(&mut self, out: &mut [u64], a: &[u64], _i: usize, b: &[u64], s: &mut [u64]) {
        self.mul(out, a, b, s);
    }

    /// A length `L >= n` for which [`Multiplier::mul_wrapped`] is cheaper than a product of
    /// `full` limbs, if there is one. By default there is none.
    fn wrap_len(&self, _n: usize, _full: usize) -> Option<usize> {
        None
    }

    /// Scratch limbs [`Multiplier::mul_wrapped`] needs for `L` limbs when no operand is
    /// longer than `n`.
    fn wrapped_scratch_len(&self, _l: usize, n: usize) -> usize {
        2 * n + self.scratch_len(n)
    }

    /// `out = a * b mod (β^L - 1)` for `L = out.len() > 0`, as some value in
    /// `[0, β^L - 1]` (both ends stand for zero). Needs `scratch.len() >=
    /// wrapped_scratch_len(L, max(a.len(), b.len()))`. By default, the full product
    /// folded.
    fn mul_wrapped(&mut self, out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
        let (p, s) = scratch.split_at_mut(a.len() + b.len());
        self.mul(p, a, b, s);
        mul::fold_wrapped(out, p);
    }

    /// [`Multiplier::mul_wrapped`] where `b` is power `i` of the table, as in
    /// [`Multiplier::mul_power`].
    fn mul_power_wrapped(
        &mut self,
        out: &mut [u64],
        a: &[u64],
        _i: usize,
        b: &[u64],
        s: &mut [u64],
    ) {
        self.mul_wrapped(out, a, b, s);
    }
}

core::cfg_select! {
    any(
        test,
        feature = "__internals",
        kani,
        all(
            not(feature = "cache"),
            not(target_arch = "wasm32"),
            not(all(
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            ))
        )
    ) => {
        /// [`mul::mul`] as a [`Multiplier`].
        pub(crate) struct Karatsuba;

        impl Multiplier for Karatsuba {
            fn scratch_len(&self, n: usize) -> usize {
                mul::scratch_len(n)
            }

            fn mul(&mut self, out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
                mul::mul(out, a, b, scratch);
            }
        }
    }
    _ => {}
}

/// How [`dc`] converts its leaves, selected statically so unreachable leaf backends
/// are never instantiated.
pub(crate) trait DecodeLeaf {
    fn decode(out: &mut [u64], digits: &[u8]) -> usize;
}

/// Chunk parse and [`mul_add_chunks`].
#[cfg(any(
    test,
    feature = "__internals",
    kani,
    not(all(
        feature = "cache",
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))
))]
mod horner {
    use super::{DecodeLeaf, LEAF, mul_add_chunks};

    pub(crate) struct HornerLeaf;

    impl DecodeLeaf for HornerLeaf {
        #[inline(always)]
        fn decode(out: &mut [u64], digits: &[u8]) -> usize {
            let chunks = digits.len().div_ceil(super::CHUNK);
            let mut parsed = [0u64; LEAF];
            crate::common::values(digits, &mut parsed[..chunks]);
            mul_add_chunks(out, 0, &parsed[..chunks])
        }
    }
}

#[cfg(any(
    test,
    feature = "__internals",
    kani,
    not(all(
        feature = "cache",
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))
))]
pub(crate) use horner::HornerLeaf;

/// `matrix::leaf`. With `cache`, its table is retained; explicit use in tests without
/// `cache` builds an owned table for each leaf invocation.
#[cfg(any(
    test,
    all(
        feature = "cache",
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )
))]
mod matrix_leaf {
    use super::DecodeLeaf;

    pub(crate) struct MatrixLeaf;

    impl DecodeLeaf for MatrixLeaf {
        #[inline(always)]
        fn decode(out: &mut [u64], digits: &[u8]) -> usize {
            crate::matrix::leaf(out, digits).expect("`decode_with` validates the digits")
        }
    }
}

/// With `cache`, `MatrixLeaf` where it was measured faster (NEON); otherwise `HornerLeaf`
/// avoids rebuilding a matrix table at every leaf.
pub(crate) type BestLeaf = core::cfg_select! {
    all(
        feature = "cache",
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ) => matrix_leaf::MatrixLeaf,
    _ => HornerLeaf,
};

/// [`decode`], multiplying with `m`.
///
/// # Errors
/// Returns the same invalid-character and insufficient-buffer errors as [`decode`].
#[cfg(any(test, feature = "__internals", kani))]
pub fn decode_with(
    input: &[u8],
    output: &mut [u8],
    m: &mut impl Multiplier,
) -> Result<usize, Error> {
    decode_with_leaf::<HornerLeaf>(input, output, m)
}

/// [`decode_with`], with leaves converted by `L`.
#[cfg(any(test, feature = "__internals", kani))]
pub(crate) fn decode_with_leaf<L: DecodeLeaf>(
    input: &[u8],
    output: &mut [u8],
    m: &mut impl Multiplier,
) -> Result<usize, Error> {
    let (zeros, digits) = split_zeros(input);
    let result = if digits.len() <= min_digits() {
        crate::batched::decode_parts(input, digits, output)
    } else {
        decode_parts::<L>(digits, zeros, output, m)
    };
    Ok(result?)
}

/// Divide-and-conquer conversion after stripping leading `'1'` bytes.
/// Requires more than [`min_digits`] significant characters.
pub(crate) fn decode_parts<L: DecodeLeaf>(
    digits: &[u8],
    zeros: usize,
    output: &mut [u8],
    m: &mut impl Multiplier,
) -> Result<usize, DecodeError> {
    let limbs = decode_value::<L>(digits, zeros, output.len(), m)?;
    Ok(write_bytes(zeros, &limbs, output)?)
}

/// The trimmed little-endian value of `digits`, in the conversion arena.
/// `capacity` bounds the decoded length for the early capacity check. Plain and
/// checked decoding share this arena and arithmetic.
// Not inlined natively: Karatsuba decoding inlined this into the dispatcher, whose 4 KiB
// frame made 0-1 byte decodes 1.3-1.7x slower (M5, Zen 5). Wasm has no stack probes, and
// inlining made 8-32 byte decodes 5-12% faster there (V8).
#[cfg_attr(not(target_family = "wasm"), inline(never))]
pub(crate) fn decode_value<L: DecodeLeaf>(
    digits: &[u8],
    zeros: usize,
    capacity: usize,
    m: &mut impl Multiplier,
) -> Result<Vec<u64>, DecodeError> {
    assert!(
        digits.len() > min_digits(),
        "value is too short for divide and conquer"
    );
    debug_assert_ne!(digits[0], b'1');
    let n = digits.len().div_ceil(CHUNK);
    // Fail before allocating or computing anything. The first digit is not '1', so the
    // value is at least 58^(d - 1), which takes more than (d - 1) * 0.732 bytes.
    let min_len = ((digits.len() - 1) as u128 * 732 / 1000) as usize + 1;
    if capacity < zeros + min_len {
        return Err(DecodeError::BufferTooSmall);
    }
    if !all_valid(digits) {
        return Err(invalid(digits, zeros));
    }
    let max_leaf = max_leaf();
    let (unit, levels) = split_unit_leaf(n, max_leaf);
    let e = unit << (levels - 1);
    // Each product is `hi * BASE^e'` with `hi < BASE^e` (`BASE < 2^59`) and `e' <= e`,
    // or the square of a smaller power.
    m.prepare(product_len(e, stored(e)));
    let table_len = table_len(unit, levels);
    // `mul_power` writes `p.limbs.len() + hn` limbs, which can exceed `full_limbs(n)` by
    // one zero top limb when `full_limbs(p.exp) + full_limbs(n - p.exp) == full_limbs(n) + 1`.
    let out_limbs = full_limbs(n) + 1;
    let mut arena_len = 0;
    if levels >= 2 {
        let mut plans = [(0usize, 0usize); MAX_LEVELS];
        for (i, slot) in plans[..levels - 1].iter_mut().enumerate() {
            let exp = unit << i;
            let s = stored(exp);
            *slot = (s, product_len(exp, s));
        }
        arena_len = m.reserve_power_arena(&plans[..levels - 1]);
    }
    if arena_len == 0 {
        let mut buf = vec![0; out_limbs + table_len + dc_scratch_len(m, e)];
        let (limbs, rest) = buf.split_at_mut(out_limbs);
        let (table, scratch) = rest.split_at_mut(table_len);
        let powers = powers(unit, levels, table, scratch, m, true);
        let len = dc::<L>(
            limbs,
            n,
            digits,
            &powers[..levels],
            scratch,
            &[],
            m,
            max_leaf,
        );
        m.clear_powers();
        buf.truncate(len);
        return Ok(buf);
    }
    let hi_chunks = n - e;
    let hi_cap = full_limbs(hi_chunks) + 1;
    let lo_cap = full_limbs(e) + 1;
    let root_mul_scratch = m.scratch_len(full_limbs(e));
    let child_e = e / 2;
    // `powers_in()` squares `powers[levels - 2]` (`stored(child_e) <= full_limbs(child_e)`
    // limbs) while the child subtrees split at most at `child_e`.
    let child_scratch_len = dc_scratch_len(m, child_e);
    // Pool Phase 1 (child scratch + prepared child powers) and Phase 2 (root output +
    // root multiply scratch) in the front of one buffer so they never overlap in peak
    // heap, without splitting into multiple large allocations.
    let front_len = (child_scratch_len + arena_len).max(out_limbs + root_mul_scratch);
    let mut buf = vec![0; front_len + table_len + hi_cap + lo_cap];
    let (front, work) = buf.split_at_mut(front_len);
    let (table, halves) = work.split_at_mut(table_len);
    let (hi_buf, lo_buf) = halves.split_at_mut(hi_cap);
    let (root, hn, ln) = {
        let (child_scratch, arena) = front.split_at_mut(child_scratch_len);
        let arena = &mut arena[..arena_len];
        let powers = powers_in(unit, levels, table, child_scratch, arena, m, true);
        let root = powers[levels - 1];
        let child_powers = &powers[..levels - 1];
        let (hi_digits, lo_digits) = digits.split_at(digits.len() - root.exp * CHUNK);
        let hn = dc::<L>(
            hi_buf,
            hi_chunks,
            hi_digits,
            child_powers,
            child_scratch,
            arena,
            m,
            max_leaf,
        );
        let ln = dc::<L>(
            lo_buf,
            root.exp,
            lo_digits,
            child_powers,
            child_scratch,
            arena,
            m,
            max_leaf,
        );
        m.clear_powers();
        (root, hn, ln)
    };
    let (limbs, root_scratch) = front.split_at_mut(out_limbs);
    let end = root.shift + root.limbs.len() + hn;
    let product_out = &mut limbs[..end];
    let (prefix, product) = product_out.split_at_mut(root.shift);
    prefix.fill(0);
    m.mul_power(product, &hi_buf[..hn], levels - 1, root.limbs, root_scratch);
    let carry = mul::add_assign(product_out, &lo_buf[..ln]);
    debug_assert!(!carry);
    let len = trimmed_len(product_out);
    buf.truncate(len);
    Ok(buf)
}

/// `limbs[..len] = limbs[..len] * BASE + c`. Returns the new length.
///
/// This and [`mul_add_base2`] repeat `batched.rs`'s kernel, which works on output
/// bytes, for `u64` limbs.
fn mul_add_base(limbs: &mut [u64], len: usize, c: u64) -> usize {
    let mut carry = c;
    for l in &mut limbs[..len] {
        (*l, carry) = l.carrying_mul(BASE, carry);
    }
    if carry == 0 {
        return len;
    }
    limbs[len] = carry;
    len + 1
}

/// `limbs[..len] = (limbs[..len] * BASE + c1) * BASE + c2`. Returns the new length.
///
/// The second pass runs one limb behind the first, so the CPU overlaps their carry
/// chains: about twice the throughput of two [`mul_add_base`] calls.
fn mul_add_base2(limbs: &mut [u64], len: usize, c1: u64, c2: u64) -> usize {
    // Keep the unused limbs available for the two possible carry limbs.
    let (active, spare) = limbs.split_at_mut(len);
    let Some((first, mut rest)) = active.split_first_mut() else {
        let len = mul_add_base(limbs, 0, c1);
        return mul_add_base(limbs, len, c2);
    };
    // `p` is one limb ahead of `previous`, after the first pass only.
    let (mut p, mut k1) = first.carrying_mul(BASE, c1);
    let mut k2 = c2;
    let mut previous = first;
    let step = |current: &mut u64, previous: &mut u64, p: &mut u64, k1: &mut u64, k2: &mut u64| {
        let (next, carry1) = current.carrying_mul(BASE, *k1);
        (*previous, *k2) = p.carrying_mul(BASE, *k2);
        *p = next;
        *k1 = carry1;
    };
    if UNROLL_PAIRED {
        while let [a, b, c, d, tail @ ..] = rest {
            step(a, previous, &mut p, &mut k1, &mut k2);
            step(b, a, &mut p, &mut k1, &mut k2);
            step(c, b, &mut p, &mut k1, &mut k2);
            step(d, c, &mut p, &mut k1, &mut k2);
            previous = d;
            rest = tail;
        }
    }
    for current in rest {
        step(current, previous, &mut p, &mut k1, &mut k2);
        previous = current;
    }
    (*previous, k2) = p.carrying_mul(BASE, k2);
    // The first pass's carry, if non-zero, is its new top limb.
    let (carry, extra) = if k1 != 0 {
        let (lo, hi) = k1.carrying_mul(BASE, k2);
        ([lo, hi], 1 + usize::from(hi != 0))
    } else {
        ([k2, 0], usize::from(k2 != 0))
    };
    // Check space once, then use fixed stores instead of a variable-length copy.
    match &mut spare[..extra] {
        [] => {}
        [first] => *first = carry[0],
        [first, second] => {
            *first = carry[0];
            *second = carry[1];
        }
        _ => unreachable!(),
    }
    len + extra
}

/// Folds `chunks` (most significant first) into `limbs[..len]`. Returns the new length.
fn mul_add_chunks(limbs: &mut [u64], len: usize, chunks: &[u64]) -> usize {
    let (pairs, last) = chunks.as_chunks::<2>();
    let len = pairs
        .iter()
        .fold(len, |len, &[c1, c2]| mul_add_base2(limbs, len, c1, c2));
    last.iter().fold(len, |len, &c| mul_add_base(limbs, len, c))
}

/// Writes `zeros` zero bytes, then `limbs` (trimmed, little-endian) as big-endian bytes.
pub(crate) fn write_bytes(
    zeros: usize,
    limbs: &[u64],
    output: &mut [u8],
) -> Result<usize, BufferTooSmall> {
    let top = limbs.last().map_or(0, |l| l.leading_zeros() as usize / 8);
    let total = zeros + limbs.len() * 8 - top;
    let out = output.get_mut(..total).ok_or(BufferTooSmall)?;
    let (z, rest) = out.split_at_mut(zeros);
    z.fill(0);
    // Whole limbs as fixed 8-byte stores; a variable-length copy per limb compiles
    // to one `memcpy` call each. Only the top limb can be short.
    let (head, full) = rest.as_rchunks_mut::<8>();
    for (dst, l) in full.iter_mut().rev().zip(limbs) {
        *dst = l.to_be_bytes();
    }
    if let Some(l) = limbs.get(full.len()) {
        head.copy_from_slice(&l.to_be_bytes()[8 - head.len()..]);
    }
    Ok(total)
}

/// `BASE^exp`, stored as `limbs` shifted left by `shift` limbs.
/// `58 = 2 * 29`, so large powers end in zero limbs; dropping them shortens products.
#[derive(Clone, Copy, Default)]
pub(crate) struct Power<'a> {
    pub(crate) exp: usize,
    pub(crate) limbs: &'a [u64],
    pub(crate) shift: usize,
}

impl<'a> Power<'a> {
    fn new(exp: usize, limbs: &'a [u64], shift: usize) -> Self {
        let mut limbs = limbs;
        while let [rest @ .., 0] = limbs {
            limbs = rest;
        }
        let mut zeros = 0;
        while let [0, rest @ ..] = limbs {
            limbs = rest;
            zeros += 1;
        }
        Power {
            exp,
            limbs,
            shift: shift + zeros,
        }
    }
}

/// More than [`split_unit_leaf`] can return for any `usize`.
pub(crate) const MAX_LEVELS: usize = usize::BITS as usize;

/// The smallest `levels` with `unit = ceil(n / 2^levels) <= leaf`, and that `unit`.
///
/// [`dc`] splits at `unit * 2^i` chunks for `i < levels`, so the top split is at about
/// `n / 2` and every level is balanced.
pub(crate) fn split_unit_leaf(n: usize, leaf: usize) -> (usize, usize) {
    let (mut unit, mut levels) = (n, 0);
    while unit > leaf {
        unit = unit.div_ceil(2);
        levels += 1;
    }
    (unit, levels)
}

/// Limbs of `table` that [`powers`] uses.
///
/// Slot 0 holds `BASE^unit`, at most `full_limbs(unit)` limbs; slot `i` holds the square
/// of power `i - 1`, so twice its [`stored`] length.
pub(crate) fn table_len(unit: usize, levels: usize) -> usize {
    (1..levels)
        .map(|i| 2 * stored(unit << (i - 1)))
        .sum::<usize>()
        + full_limbs(unit)
}

/// At least the limbs of `BASE^e`: `BASE < 2^59`, so `ceil(59e / 64) = e - floor(5e / 64)`.
/// Split by 64 so `5 * e` cannot overflow 32-bit `usize`, and avoiding 64-bit multiplies.
pub(crate) const fn full_limbs(e: usize) -> usize {
    e - 5 * (e / 64) - 5 * (e % 64) / 64
}

/// At most the limbs a [`Power`] keeps of `BASE^e`. `BASE < 2^59`, and
/// `BASE^e = 2^(10e) * 29^(10e)` ends in exactly `10e` zero bits, so dropping its low
/// zero limbs leaves at most `ceil(59e / 64) - floor(10e / 64)`.
const fn stored(e: usize) -> usize {
    full_limbs(e) - 10 * (e / 64) - 5 * (e % 64) / 32
}

/// The longest product with the power `BASE^e` when it is stored in `stored` limbs: the
/// other operand is below `BASE^e < 2^(59 e)` (see [`dc`]).
const fn product_len(e: usize, stored: usize) -> usize {
    full_limbs(e) + stored
}

/// `BASE^(unit * 2^i)` for `i < levels`, stored in `table`, which needs
/// [`table_len`] limbs. With `prepare`, hands each power but the last to
/// [`Multiplier::prepare_power`] for [`dc`]'s products.
pub(crate) fn powers<'a>(
    unit: usize,
    levels: usize,
    table: &'a mut [u64],
    scratch: &mut [u64],
    m: &mut impl Multiplier,
    prepare: bool,
) -> [Power<'a>; MAX_LEVELS] {
    powers_in(unit, levels, table, scratch, &mut [], m, prepare)
}

fn powers_in<'a>(
    unit: usize,
    levels: usize,
    mut table: &'a mut [u64],
    scratch: &mut [u64],
    arena: &mut [u64],
    m: &mut impl Multiplier,
    prepare: bool,
) -> [Power<'a>; MAX_LEVELS] {
    let mut powers = [Power::default(); MAX_LEVELS];
    let p;
    (p, table) = table.split_at_mut(full_limbs(unit));
    p[0] = 1;
    // BASE^unit, at most LEAF chunks at a time: the encoders' units can be larger.
    let zeros = [0; LEAF];
    let len = (0..unit).step_by(LEAF).fold(1, |len, i| {
        mul_add_chunks(p, len, &zeros[..LEAF.min(unit - i)])
    });
    let mut last = Power::new(unit, &p[..len], 0);
    powers[0] = last;
    // Indexed writes avoid a return copy; this extent bounds every loop index.
    let levels = powers[..levels].len();
    #[allow(clippy::needless_range_loop, reason = "avoid a 2 KiB return copy")]
    for i in 1..levels {
        if prepare {
            m.prepare_power_in(
                i - 1,
                last.limbs,
                product_len(last.exp, last.limbs.len()),
                arena,
            );
        }
        let sq;
        (sq, table) = table.split_at_mut(2 * last.limbs.len());
        if prepare {
            m.mul_power_in(sq, last.limbs, i - 1, last.limbs, scratch, arena);
        } else {
            m.mul(sq, last.limbs, last.limbs, scratch);
        }
        last = Power::new(2 * last.exp, sq, 2 * last.shift);
        powers[i] = last;
    }
    powers
}

/// Upper bound on the scratch limbs [`dc`] (and [`powers`]) use when the top split is
/// at `e` chunks.
///
/// A node splitting at `e` chunks holds `full_limbs(e)` limbs while it multiplies
/// operands of at most `full_limbs(e)` limbs or recurses into children that split at
/// most at `e / 2`. Computing the exact maximum down the power-of-two chain guarantees
/// sufficiency even for custom multipliers whose `scratch_len(n)` grows slowly (such as
/// `n`, where `full_limbs(e / 2) + full_limbs(e / 2)` can exceed `full_limbs(e)` by 1).
fn dc_scratch_len(m: &impl Multiplier, e: usize) -> usize {
    let mut need = 0;
    let mut prefix = 0;
    let mut cur = e;
    while cur > 0 {
        let limbs = full_limbs(cur);
        // Each node reserves `limbs + 1` for `t` so child `dc` calls have the extra top
        // limb for `mul_power`; trimmed operands remain at most `limbs`.
        need = need.max(prefix + limbs + 1 + m.scratch_len(limbs));
        prefix += limbs + 1;
        if !cur.is_multiple_of(2) {
            break;
        }
        cur /= 2;
    }
    need
}

/// Writes the value of `digits`, which must be valid, to `out` as little-endian limbs
/// and returns its trimmed length. `n` is the chunk count `digits.len().div_ceil(CHUNK)`;
/// requires `out.len() >= full_limbs(n) + 1` and `dc_scratch_len(m, e)` limbs of `scratch`
/// for the top split `e` in `powers`. `out` and `scratch` may hold anything on entry.
#[allow(
    clippy::too_many_arguments,
    reason = "internal divide-and-conquer worker passes power arena alongside scratch"
)]
fn dc<L: DecodeLeaf>(
    out: &mut [u64],
    n: usize,
    digits: &[u8],
    powers: &[Power<'_>],
    scratch: &mut [u64],
    arena: &[u64],
    m: &mut impl Multiplier,
    max_leaf: usize,
) -> usize {
    debug_assert_eq!(n, digits.len().div_ceil(CHUNK));
    debug_assert!(out.len() > full_limbs(n));
    if n <= max_leaf {
        return L::decode(out, digits);
    }
    // value = hi * BASE^p.exp + lo. `powers[0].exp <= max_leaf`, so `p` exists,
    // and the next power is at least `n`, so `hi` is no longer than `lo`.
    let end = powers.partition_point(|p| p.exp < n);
    let (p, _) = powers[..end].split_last().expect("a power below n");
    let i = end - 1;
    let (hi, lo) = digits.split_at(digits.len() - p.exp * CHUNK);
    let hi_chunks = n - p.exp;
    let lo_limbs = full_limbs(p.exp) + 1;
    // `t` holds `hi`, then `lo`, with one extra limb for child `mul_power` outputs.
    let (t, scratch) = scratch.split_at_mut(lo_limbs);
    let hi_limbs = full_limbs(hi_chunks) + 1;
    let hn = dc::<L>(
        &mut t[..hi_limbs],
        hi_chunks,
        hi,
        powers,
        scratch,
        arena,
        m,
        max_leaf,
    );
    let end = p.shift + p.limbs.len() + hn;
    let out = &mut out[..end];
    let (prefix, product) = out.split_at_mut(p.shift);
    prefix.fill(0);
    m.mul_power_in(product, &t[..hn], i, p.limbs, scratch, arena);
    let ln = dc::<L>(t, p.exp, lo, powers, scratch, arena, m, max_leaf);
    // lo < BASE^p.exp, so it fits below `end` and the sum does not overflow.
    let carry = mul::add_assign(out, &t[..ln]);
    debug_assert!(!carry);
    trimmed_len(out)
}

/// Length of `limbs` without its high zero limbs.
#[inline(always)]
pub(crate) fn trimmed_len(limbs: &[u64]) -> usize {
    limbs.iter().rposition(|&l| l != 0).map_or(0, |i| i + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batched::decode_batched;
    use crate::tests::{Decode, decode_vec, random_string};
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    /// Every top-limb width and limb count, into exact, oversized and short buffers.
    #[test]
    fn write_bytes_around_limb_boundaries() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(11);
        for len in 0..=33 {
            let mut value = vec![0u8; len];
            rng.fill_bytes(&mut value);
            if let Some(b) = value.first_mut() {
                *b |= 1;
            }
            let limbs: Vec<u64> = value
                .rchunks(8)
                .map(|c| c.iter().fold(0, |v, &b| (v << 8) | u64::from(b)))
                .collect();
            for zeros in [0, 1, 7, 8, 9] {
                let total = zeros + len;
                for extra in [0, 1, 8, 9] {
                    let at = format!("{len} bytes, {zeros} zeros, {extra} extra");
                    let mut out = vec![0xA5; total + extra];
                    assert_eq!(write_bytes(zeros, &limbs, &mut out), Ok(total), "{at}");
                    let (z, rest) = out.split_at(zeros);
                    assert!(z.iter().all(|&b| b == 0), "{at}: zero prefix");
                    assert_eq!(rest[..len], value, "{at}");
                    assert!(rest[len..].iter().all(|&b| b == 0xA5), "{at}: tail");
                }
                if let Some(short) = total.checked_sub(1) {
                    let r = write_bytes(zeros, &limbs, &mut vec![0; short]);
                    assert_eq!(r, Err(BufferTooSmall), "{len} bytes, {zeros} zeros");
                }
            }
        }
    }

    #[test]
    #[should_panic(expected = "value is too short for divide and conquer")]
    fn normalized_decoder_rejects_short_values() {
        decode_parts::<HornerLeaf>(b"2", 0, &mut [0; 1], &mut Karatsuba).unwrap();
    }

    #[test]
    fn invalid_index_includes_zero_prefix() {
        let mut digits = vec![b'2'; min_digits() + 20];
        for index in [0, 7, digits.len() - 1] {
            digits[index] = b'0';
            for zeros in [0, 1, 17] {
                let error = decode_value::<HornerLeaf>(
                    &digits,
                    zeros,
                    zeros + digits.len(),
                    &mut Karatsuba,
                );
                assert_eq!(
                    error,
                    Err(DecodeError::InvalidCharacter {
                        index: zeros + index
                    })
                );
            }
            digits[index] = b'2';
        }
    }

    /// The interleaved passes must match two sequential passes, including new top limbs,
    /// for lengths that exercise the four-limb loop and every remainder.
    #[test]
    fn paired_limb_update_matches_sequential() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(72);
        for len in 0..=9 {
            for top in [0, 1, BASE - 1, u64::MAX] {
                for c1 in [0, 1, BASE - 1, rng.next_u64() % BASE] {
                    for c2 in [0, 1, BASE - 1, rng.next_u64() % BASE] {
                        let mut paired: [u64; 11] = core::array::from_fn(|_| rng.next_u64());
                        if len > 0 {
                            paired[len - 1] = top;
                        }
                        let mut sequential = paired;
                        let pn = mul_add_base2(&mut paired, len, c1, c2);
                        let sn = mul_add_base(&mut sequential, len, c1);
                        let sn = mul_add_base(&mut sequential, sn, c2);
                        assert_eq!((pn, paired), (sn, sequential), "len {len}");
                    }
                }
            }
        }
    }

    /// [`decode`] with each leaf.
    const LEAVES: [(&str, Decode); 2] = [
        ("horner", |s, out| {
            decode_with_leaf::<HornerLeaf>(s, out, &mut Karatsuba)
        }),
        ("matrix", |s, out| {
            decode_with_leaf::<matrix_leaf::MatrixLeaf>(s, out, &mut Karatsuba)
        }),
    ];

    /// Large inputs, where bs58 is too slow to serve as the reference.
    #[test]
    fn matches_batched() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(3);
        let t = min_digits();
        // 163_850 digits are 16385 chunks, whose first leaf has 2 chunks.
        for len in [t + 1, 2 * t + 1, 10_000, 40_960, 100_001, 163_850] {
            // 58^len - 1 maximises carries.
            let max = "z".repeat(len);
            let min = format!("2{}", "1".repeat(len - 1));
            let zeros = format!("111{max}");
            for s in [random_string(&mut rng, len), max, min, zeros] {
                let want = decode_vec(decode_batched, &s);
                for (name, f) in LEAVES {
                    assert_eq!(decode_vec(f, &s), want, "{name}, len {len}");
                }
            }
        }
    }

    /// A [`Multiplier`] that checks what [`decode_with`] promises: `prepare` comes once
    /// and first, its `len` bounds every product, `mul` gets the scratch that
    /// `scratch_len` asks for, powers are prepared in order, and `mul_power` gets the
    /// power prepared under its index, in products no longer than the `len` given then.
    struct Checked {
        len: Option<usize>,
        calls: usize,
        /// Products with a prepared power.
        power_calls: usize,
        /// Number of `clear_powers` calls.
        cleared: usize,
        /// Whether to request the two-phase root-split path.
        prepares: bool,
        /// Address, length and product bound of each prepared power.
        powers: Vec<(usize, usize, usize)>,
    }

    impl Checked {
        fn new() -> Self {
            Checked {
                len: None,
                calls: 0,
                power_calls: 0,
                cleared: 0,
                prepares: false,
                powers: Vec::new(),
            }
        }

        fn preparing() -> Self {
            Checked {
                prepares: true,
                ..Self::new()
            }
        }
    }

    impl Multiplier for Checked {
        fn prepare(&mut self, len: usize) {
            assert_eq!(self.len.replace(len), None, "prepare called twice");
        }

        fn reserve_power_arena(&mut self, plans: &[(usize, usize)]) -> usize {
            if self.prepares && !plans.is_empty() {
                plans.len()
            } else {
                0
            }
        }

        fn prepare_power_in(&mut self, i: usize, b: &[u64], len: usize, arena: &mut [u64]) {
            if self.prepares {
                assert!(i < arena.len(), "arena too small for power {i}");
                arena[i] = (b.len() as u64) ^ 0xA5A5_A5A5_A5A5_A5A5;
            }
            self.prepare_power(i, b, len);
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
            if self.prepares && i < self.powers.len() {
                assert_eq!(arena[i], (b.len() as u64) ^ 0xA5A5_A5A5_A5A5_A5A5);
            }
            self.mul_power(out, a, i, b, s);
        }

        fn clear_powers(&mut self) {
            self.cleared += 1;
            self.powers.clear();
        }

        // More than Karatsuba needs, so a slice cut too short would show.
        fn scratch_len(&self, n: usize) -> usize {
            16 * n + 64
        }

        fn mul(&mut self, out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
            let len = self.len.expect("mul before prepare");
            assert!(a.len() + b.len() <= len, "product longer than len = {len}");
            assert!(
                scratch.len() >= self.scratch_len(a.len().max(b.len())),
                "scratch"
            );
            self.calls += 1;
            mul::mul(out, a, b, scratch);
        }

        fn prepare_power(&mut self, i: usize, b: &[u64], len: usize) {
            assert!(self.len.is_some(), "prepare_power before prepare");
            assert_eq!(i, self.powers.len(), "powers prepared out of order");
            assert!(b.len() <= len, "power {i} longer than len = {len}");
            self.powers.push((b.as_ptr().addr(), b.len(), len));
        }

        fn mul_power(&mut self, out: &mut [u64], a: &[u64], i: usize, b: &[u64], s: &mut [u64]) {
            if let Some(&(addr, n, len)) = self.powers.get(i) {
                let power = (b.as_ptr().addr(), b.len());
                assert_eq!((addr, n), power, "power {i} is not the one prepared");
                assert!(
                    a.len() + b.len() <= len,
                    "product with power {i} longer than {len}"
                );
                self.power_calls += 1;
            }
            self.mul(out, a, b, s);
        }
    }

    #[test]
    fn multiplier_contract() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5);
        // Two levels at least, so that one power is prepared.
        for len in [2 * min_digits() + 1, 10_000, 40_960] {
            let s = random_string(&mut rng, len);
            for mut m in [Checked::new(), Checked::preparing()] {
                let mut out = vec![0; len];
                let n = decode_with(s.as_bytes(), &mut out, &mut m).unwrap();
                assert_eq!(Ok(out[..n].to_vec()), decode_vec(decode, &s), "len {len}");
                assert!(m.calls > 0, "len {len}: no multiplications");
                assert!(
                    m.power_calls > 0,
                    "len {len}: no products with a prepared power"
                );
                assert_eq!(m.cleared, 1, "len {len}: clear_powers called once");
            }
        }
    }

    /// `full_limbs` limb capacity holds the maximum value `BASE^c - 1` (`"z".repeat(d)`)
    /// for every leaf length up to `LEAF * CHUNK`.
    #[test]
    fn horner_leaf_fits_full_limbs_at_max_value() {
        let max = vec![b'z'; LEAF * CHUNK];
        for d in 1..=LEAF * CHUNK {
            let chunks = d.div_ceil(CHUNK);
            let cap = full_limbs(chunks);
            let mut buf = vec![0xA5A5_A5A5_A5A5_A5A5; cap + 1];
            let len = HornerLeaf::decode(&mut buf[..cap], &max[..d]);
            assert!(len <= cap, "d = {d}");
            assert_eq!(buf[cap], 0xA5A5_A5A5_A5A5_A5A5, "d = {d}");
        }
    }

    /// Short buffers and invalid characters fail before `prepare` or any product.
    #[test]
    fn fails_early() {
        let s = "z".repeat(1 << 20);
        let invalid = format!("{s}0");
        let mut m = Checked::new();
        assert_eq!(
            decode_with(s.as_bytes(), &mut [0; 1], &mut m),
            Err(Error::BufferTooSmall)
        );
        let at = s.len();
        assert_eq!(
            decode_with(invalid.as_bytes(), &mut vec![0; at], &mut m),
            Err(Error::InvalidCharacter { index: at })
        );
        assert_eq!(
            (m.len, m.calls, m.powers.len()),
            (None, 0, 0),
            "work before the checks"
        );
    }

    /// The early length check never rejects a buffer the result fits in: the smallest
    /// value of `d` digits, `58^(d - 1)`, into a buffer of exactly its length.
    #[test]
    fn early_check_is_a_lower_bound() {
        for d in min_digits() + 1..min_digits() + 300 {
            let s = format!("2{}", "1".repeat(d - 1));
            let want = decode_vec(decode_batched, &s).unwrap();
            let mut out = vec![0; want.len()];
            assert_eq!(decode(s.as_bytes(), &mut out), Ok(want.len()), "{d} digits");
            assert_eq!(out, want);
        }
    }

    #[test]
    fn limb_bounds_do_not_overflow_usize() {
        for e in (0..=130).chain([
            u32::MAX as usize / 59,
            u32::MAX as usize / 59 + 1,
            u32::MAX as usize,
            usize::MAX / 59 + 1,
            usize::MAX,
        ]) {
            let want_full = (59 * e as u128).div_ceil(64) as usize;
            let want_stored = want_full - (10 * e as u128 / 64) as usize;
            assert_eq!(full_limbs(e), want_full, "e = {e}");
            assert_eq!(stored(e), want_stored, "e = {e}");
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    // Unproved: Z3 hit a CBMC SMT-lowering error.
    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(z3)]
    fn paired_limb_update_matches_sequential() {
        let low: u64 = kani::any();
        let top: u64 = kani::any();
        let c1: u64 = kani::any();
        let c2: u64 = kani::any();
        kani::assume(top != 0 && c1 < BASE && c2 < BASE);
        let mut paired = [low, top, 0xA5A5_A5A5_A5A5_A5A5, 0xA5A5_A5A5_A5A5_A5A5];
        let mut sequential = paired;
        let pn = mul_add_base2(&mut paired, 2, c1, c2);
        let sn = mul_add_base(&mut sequential, 2, c1);
        let sn = mul_add_base(&mut sequential, sn, c2);
        assert_eq!(pn, sn);
        for i in 0..4 {
            assert_eq!(paired[i], sequential[i]);
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::solver(z3)]
    fn single_limb_update_matches_wide_reference() {
        let low: u64 = kani::any();
        let top: u64 = kani::any();
        let c: u64 = kani::any();
        kani::assume(top != 0 && c < BASE);
        let first = low as u128 * BASE as u128 + c as u128;
        let last = top as u128 * BASE as u128 + (first >> 64);
        let mut limbs = [low, top, 0xA5A5_A5A5_A5A5_A5A5];
        let len = mul_add_base(&mut limbs, 2, c);
        let carry = (last >> 64) as u64;
        assert_eq!(len, if carry == 0 { 2 } else { 3 });
        assert_eq!(limbs[0], first as u64);
        assert_eq!(limbs[1], last as u64);
        assert_eq!(
            limbs[2],
            if carry == 0 {
                0xA5A5_A5A5_A5A5_A5A5
            } else {
                carry
            }
        );
    }
}
