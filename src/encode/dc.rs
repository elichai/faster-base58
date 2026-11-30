//! Divide-and-conquer encoding: `x = hi * BASE^e + lo` with `lo < BASE^e`, from one
//! division by a power of the table, with balanced splits as in `crate::dc`. `lo` is
//! written as exactly `10 e` digits; `hi` takes the leading ones.
//!
//! Each division is Barrett's: a quotient estimate from one product with a reciprocal of
//! the power, the remainder from a second product, then at most a few corrections. Each
//! power's reciprocal comes from one Newton step once per call, started from the square of
//! the reciprocal of the power below, and serves every division by it. All products go
//! through a [`Multiplier`].

use alloc::vec::Vec;

use core::cmp::Ordering;

use super::{bits, min_digits, split_zeros};
use crate::BufferTooSmall;
use crate::common::CHUNK;
use crate::dc::{
    MAX_LEVELS, Multiplier, Power, full_limbs as full, powers, split_unit_leaf, table_len,
    trimmed_len,
};
use crate::mul::{add_assign, fold_wrapped, sub_assign};

/// Divisors of at most this many limbs get their reciprocal by schoolbook division.
const RECIP_BASECASE: usize = 16;

#[cfg(any(not(feature = "cache"), test, feature = "__internals", kani))]
pub(crate) mod karatsuba {
    /// Inputs of more than this many bytes use divide and conquer, with leaves of at most
    /// [`DC_LEAF`] chunks, when multiplying with Karatsuba. Tuned on an M5 Pro
    /// against [`crate::encode::encode_batched`], in one binary; the NTT and malachite have their own.
    pub(crate) const DC_THRESHOLD: usize = 5120;
    pub(crate) const DC_LEAF: usize = 96;

    /// [`DC_LEAF`] when Karatsuba has the AVX-512 IFMA leaf, which makes products cheaper and
    /// so favours smaller leaves: on Zen 5, 96 took 13-29% longer than 32 at 2-8 KiB.
    const DC_IFMA_LEAF: usize = 32;

    /// [`DC_THRESHOLD`] with the IFMA leaf. On Zen 5 public encodes with divide and conquer
    /// from 384 bytes took 1.08x the time at 384 bytes, 1.03x at 448 and 0.82x at 512.
    pub(crate) const DC_IFMA_THRESHOLD: usize = 448;

    pub(crate) fn params() -> (usize, usize) {
        match crate::mul::ifma_threshold() {
            0 => (DC_THRESHOLD, DC_LEAF),
            _ => (DC_IFMA_THRESHOLD, DC_IFMA_LEAF),
        }
    }
}

#[cfg(any(test, feature = "__internals", kani))]
pub(crate) mod internals {
    use super::*;
    use crate::dc::Karatsuba;

    /// Batched encoding below the Karatsuba crossover, then divide and conquer.
    ///
    /// # Errors
    /// Returns [`BufferTooSmall`] if `output` cannot hold the encoded string.
    pub fn encode(input: &[u8], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
        encode_with(input, output, &mut Karatsuba)
    }

    /// [`encode`] with an explicit multiplier for comparisons.
    pub(crate) fn encode_with(
        input: &[u8],
        output: &mut [u8],
        m: &mut impl Multiplier,
    ) -> Result<usize, BufferTooSmall> {
        let (threshold, leaf) = karatsuba::params();
        encode_tuned(input, output, m, threshold, leaf, Leaves::Horner)
    }

    /// `encode_karatsuba` with `threshold` and `leaf` in place of `DC_THRESHOLD`
    /// and `DC_LEAF`, and leaves converted by `leaves`.
    ///
    /// # Errors
    /// Returns [`BufferTooSmall`] if `output` cannot hold the encoded string.
    pub fn encode_karatsuba_with(
        input: &[u8],
        output: &mut [u8],
        threshold: usize,
        leaf: usize,
        leaves: Leaves,
    ) -> Result<usize, BufferTooSmall> {
        encode_tuned(input, output, &mut Karatsuba, threshold, leaf, leaves)
    }
}

/// How the divide-and-conquer encoders convert their leaves.
#[cfg(any(test, feature = "__internals", kani))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Leaves {
    /// [`crate::encode::encode_batched`]'s kernel.
    Horner,
    /// `encode_matrix`'s conversion. The `cache` feature retains its table;
    /// explicit use in tests or `__internals` without `cache` builds an owned
    /// table per leaf invocation.
    Matrix,
}

#[cfg(any(test, feature = "__internals", kani))]
impl Leaves {
    /// `Leaves::Matrix` where `encode_matrix` has SIMD kernels: NEON, and AVX2 or SSE4.1
    /// on `x86_64`, where cached matrix leaves took 2-59% less time than Horner leaves
    /// in the measured Zen 5 cells. Without `cache`, use Horner so recursive leaves
    /// do not rebuild general matrix tables.
    pub(crate) const BEST: Leaves = core::cfg_select! {
        all(
            feature = "cache",
            any(
                all(
                    target_arch = "aarch64",
                    target_endian = "little",
                    target_feature = "neon"
                ),
                all(target_arch = "x86_64", target_feature = "sse2")
            )
        ) => Leaves::Matrix,
        _ => Leaves::Horner,
    };
}

/// Static leaf strategy so production builds instantiate only the leaf backend they reach.
pub(crate) trait EncodeLeaf {
    const MAX: usize;
    const NAME: &'static str;
    fn encode(x: &[u64], n: usize, pad: bool, out: &mut Out<'_>) -> Result<(), BufferTooSmall>;
}

pub(crate) type BestLeaf = core::cfg_select! {
    all(
        feature = "cache",
        any(
            all(
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            ),
            all(target_arch = "x86_64", target_feature = "sse2")
        )
    ) => matrix_leaf::MatrixLeaf,
    _ => horner::HornerLeaf,
};

#[cfg(any(not(feature = "cache"), test, feature = "__internals", kani))]
pub(crate) use horner::HornerLeaf;

#[cfg(any(
    test,
    feature = "__internals",
    kani,
    all(
        feature = "cache",
        any(
            all(
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            ),
            all(target_arch = "x86_64", target_feature = "sse2")
        )
    )
))]
pub(super) use matrix_leaf::MATRIX_LEAF;

/// Divide and conquer above `threshold` bytes, with leaves converted by `leaves`.
/// Panics unless `leaf` is in `1..=256` for Horner or `1..=1024` for Matrix.
///
/// # Errors
/// Returns [`BufferTooSmall`] if `output` cannot hold the encoded string.
#[cfg(any(test, feature = "__internals", kani))]
pub fn encode_tuned(
    input: &[u8],
    output: &mut [u8],
    m: &mut impl Multiplier,
    threshold: usize,
    leaf: usize,
    leaves: Leaves,
) -> Result<usize, BufferTooSmall> {
    match leaves {
        Leaves::Horner => check_leaf::<HornerLeaf>(leaf),
        Leaves::Matrix => check_leaf::<matrix_leaf::MatrixLeaf>(leaf),
    }
    let (zeros, x) = split_zeros(input);
    if x.len() <= threshold {
        return super::batched::encode_parts(zeros, x, output);
    }
    let n = (min_digits(bits(x)) + 2).div_ceil(CHUNK);
    if split_unit_leaf(n, leaf).1 == 0 {
        return match leaves {
            Leaves::Horner => super::batched::encode_parts(zeros, x, output),
            Leaves::Matrix => super::matrix::encode_whole(input, output),
        };
    }
    match leaves {
        Leaves::Horner => encode_parts::<HornerLeaf>(zeros, x, output, m, leaf),
        Leaves::Matrix => encode_parts::<matrix_leaf::MatrixLeaf>(zeros, x, output, m, leaf),
    }
}

fn check_leaf<L: EncodeLeaf>(leaf: usize) {
    assert!(
        (1..=L::MAX).contains(&leaf),
        "{} leaf of {leaf} chunks",
        L::NAME
    );
}

/// Converts a nonzero value large enough to split into at least two leaves.
/// Length dispatch belongs to the caller; this never falls back to another encoder.
pub(crate) fn encode_parts<L: EncodeLeaf>(
    zeros: usize,
    input: &[u8],
    output: &mut [u8],
    m: &mut impl Multiplier,
    leaf: usize,
) -> Result<usize, BufferTooSmall> {
    check_leaf::<L>(leaf);
    let (limbs, chunks) = load(input, zeros, output.len())?;
    encode_limbs::<L>(zeros, limbs, chunks, output, m, leaf)
}

#[cfg(all(feature = "check", feature = "alloc"))]
pub(crate) fn encode_staged<L: EncodeLeaf>(
    zeros: usize,
    end: usize,
    output: &mut [u8],
    m: &mut impl Multiplier,
    leaf: usize,
) -> Result<usize, BufferTooSmall> {
    check_leaf::<L>(leaf);
    let (limbs, chunks) = load(&output[zeros..end], zeros, output.len())?;
    encode_limbs::<L>(zeros, limbs, chunks, output, m, leaf)
}

fn load(x: &[u8], zeros: usize, capacity: usize) -> Result<(Vec<u64>, usize), BufferTooSmall> {
    assert!(!x.is_empty() && x[0] != 0, "expected a nonzero value");
    let min = min_digits(bits(x));
    if capacity.checked_sub(zeros).is_none_or(|rem| rem < min) {
        return Err(BufferTooSmall);
    }
    // `x < 58^(min + 2) <= BASE^n`.
    let n = (min + 2).div_ceil(CHUNK);
    // Whole limbs by 8-byte loads. Not adopted: a byte fold over each `rchunks(8)` slice,
    // a byte loop that made encodes 3% slower at 1 KiB (Zen 5) and 1% at 5 KiB (M5).
    let (head, body) = x.as_rchunks::<8>();
    let mut limbs = Vec::with_capacity(x.len().div_ceil(8));
    limbs.extend(body.iter().rev().map(|c| u64::from_be_bytes(*c)));
    if !head.is_empty() {
        limbs.push(head.iter().fold(0, |v, &b| (v << 8) | b as u64));
    }
    Ok((limbs, n))
}

// Shared by borrowed and staged input. Not inlined: IFMA Karatsuba encoding inlined this
// into the dispatcher, whose 4.5 KiB frame made 1-byte encodes 1.24x slower (Zen 5).
#[inline(never)]
fn encode_limbs<L: EncodeLeaf>(
    zeros: usize,
    x: Vec<u64>,
    n: usize,
    output: &mut [u8],
    m: &mut impl Multiplier,
    leaf: usize,
) -> Result<usize, BufferTooSmall> {
    let (unit, levels) = split_unit_leaf(n, leaf);
    assert!(levels != 0, "value is too short for divide and conquer");
    let e = unit << (levels - 1);
    // No divisor, quotient or remainder is longer than BASE^e, at most `full(e)` limbs, and
    // no product longer than twice that plus one.
    m.prepare(2 * full(e) + 2);

    let (ones, out) = output.split_at_mut(zeros);
    let table_len = table_len(unit, levels);
    let scratch_len = m.scratch_len(e).max(divisor_scratch_len(full(e) + 1, m));
    let mut power_work = vec![0; table_len + scratch_len];
    let (table, scratch) = power_work.split_at_mut(table_len);
    let powers = powers(unit, levels, table, scratch, m, false);
    let mut storage = vec![0; powers[..levels].iter().map(Divisor::storage_len).sum()];
    let mut data = &mut storage[..];
    let mut divs = [Divisor::default(); MAX_LEVELS];
    for (i, p) in powers[..levels].iter().enumerate() {
        let slot;
        (slot, data) = data.split_at_mut(Divisor::storage_len(p));
        let below = i.checked_sub(1).map(|prev| &divs[prev]);
        divs[i] = Divisor::new(p, below, slot, scratch, m);
    }
    let divs = &divs[..levels];
    let (root, child_divs) = divs.split_last().expect("levels is nonzero");

    // The root divisor serves only this division, so run it before preparing child powers
    // and reuse `power_work` (whose `table` is now dead), then release `x` and `power_work`
    // before allocating the smaller child scratch and prepared transforms.
    let root_qn = root.qn();
    let mut root_halves = vec![0; 2 * root_qn + 1];
    let (hi, lo) = root_halves.split_at_mut(root_qn + 1);
    let root_scratch_len = divide_scratch_len(root, m);
    if power_work.len() < root_scratch_len {
        power_work.resize(root_scratch_len, 0);
    }
    let (hn, ln) = divide(&x, root, levels - 1, hi, lo, &mut power_work, m);
    drop(x);
    drop(power_work);

    // The top divisor serves one division; the others at least two, so their products
    // may keep work on them.
    if !child_divs.is_empty() {
        let mut plans = [(0usize, 0usize); 2 * MAX_LEVELS];
        for (i, d) in child_divs.iter().enumerate() {
            let (dn, qn) = (d.pn.len(), d.qn());
            plans[2 * i] = (dn, qn + dn);
            plans[2 * i + 1] = (d.inv().len(), 2 * qn + 1);
        }
        m.reserve_powers(&plans[..2 * child_divs.len()]);
    }
    for (i, d) in child_divs.iter().enumerate() {
        let (dn, qn) = (d.pn.len(), d.qn());
        m.prepare_power(2 * i, d.pn, qn + dn);
        m.prepare_power(2 * i + 1, d.inv(), 2 * qn + 1);
    }
    let mut scratch = vec![0; node_scratch_len(child_divs, m)];
    let mut out = Out { buf: out, pos: 0 };
    let tree = Tree {
        divs: child_divs,
        leaf,
    };
    let lo = &lo[..ln];
    if hn == 0 {
        node::<L>(lo, root.exp, false, &tree, &mut out, &mut scratch, m)?;
    } else {
        node::<L>(
            &hi[..hn],
            n - root.exp,
            false,
            &tree,
            &mut out,
            &mut scratch,
            m,
        )?;
        node::<L>(lo, root.exp, true, &tree, &mut out, &mut scratch, m)?;
    }
    ones.fill(b'1');
    Ok(zeros + out.pos)
}

/// The power `BASE^exp`, ready for division: `pn << (64 shift)` is the power shifted left
/// by `bits`, so that the top bit of `pn` is set, and [`Divisor::inv`] is a reciprocal for
/// quotients of up to `qn = pn.len() + shift` limbs.
#[derive(Clone, Copy, Default)]
struct Divisor<'a> {
    exp: usize,
    shift: usize,
    bits: u32,
    pn: &'a [u64],
    /// A reciprocal of `pn β^(shift + 1)` as [`reciprocal`] gives, in `qn + 2` limbs: one
    /// limb more than divisions need, so that its square can start the next power's.
    recip: &'a [u64],
}

impl<'a> Divisor<'a> {
    fn storage_len(p: &Power<'_>) -> usize {
        2 * p.limbs.len() + p.shift + 2
    }

    /// `below` is the divisor of the power whose square `p` is, if any. `data` has
    /// [`Self::storage_len`] limbs; `s` needs [`divisor_scratch_len`]`(qn + 1, m)`.
    fn new(
        p: &Power<'_>,
        below: Option<&Divisor<'_>>,
        data: &'a mut [u64],
        s: &mut [u64],
        m: &mut impl Multiplier,
    ) -> Self {
        debug_assert_eq!(data.len(), Self::storage_len(p));
        let bits = p.limbs.last().expect("powers are not zero").leading_zeros();
        let (pn, recip) = data.split_at_mut(p.limbs.len());
        shl(pn, p.limbs, bits);
        debug_assert_eq!(pn.last().copied().unwrap() >> 63, 1);
        let n = pn.len() + p.shift + 1;
        let (a, s) = s.split_at_mut(n);
        a[..n - pn.len()].fill(0);
        a[n - pn.len()..].copy_from_slice(pn);
        let h = n - (n - 1) / 2;
        match below {
            // `qn` doubles from one power to the next, or doubles less one, so `a'` below has
            // `h` limbs: always for powers of the table. The bound needs `p` to be exactly
            // the square of the power below, so that is checked in release builds too.
            Some(b) if n > RECIP_BASECASE && p.exp == 2 * b.exp && b.recip.len() == h + 1 => {
                // `pn β^shift` is the power times `2^bits`, so with `a' = pn' β^(shift' + 1)`
                // below, `a = a'^2 2^(bits - 2 bits') / β` and `(β^(2h) / a')^2` is
                // `2^k β^(n+h) / a`.
                let k = 64 * (3 * h - n - 1) + bits as usize - 2 * b.bits as usize;
                reciprocal_from_square(recip, a, b.recip, k, s, m);
            }
            _ => {
                debug_assert!(
                    below.is_none() || n <= RECIP_BASECASE,
                    "not from the square"
                );
                reciprocal(recip, a, s, m)
            }
        }
        Divisor {
            exp: p.exp,
            shift: p.shift,
            bits,
            pn,
            recip,
        }
    }

    fn qn(&self) -> usize {
        self.pn.len() + self.shift
    }

    /// `floor(β^(2 qn) / (pn β^shift))`, or one less, in `qn + 1` limbs: `recip / β`.
    fn inv(&self) -> &[u64] {
        &self.recip[1..]
    }
}

/// Padded divisor plus reciprocal construction scratch, for `n = qn + 1` limbs.
fn divisor_scratch_len(n: usize, m: &impl Multiplier) -> usize {
    n + recip_scratch_len(n, m)
}

/// Splits `x < BASE^(2 exp)` by the power `d` (number `i` of the table): writes
/// `x / BASE^exp` to `hi` (`qn + 1` limbs) and `x % BASE^exp` to `lo` (`qn` limbs), and
/// returns their trimmed lengths. Needs [`divide_scratch_len`] limbs of `s`.
///
/// With `P = (pn >> bits) β^shift` the power and `A = (x >> 64 shift) << bits`, the
/// quotient is `floor(A / pn)`: the low `shift` limbs of `x` only reach the remainder.
/// `x < P^2` gives `A < β^(dn + qn)` and a quotient below `β^qn`. Barrett with `inv` gives
/// an estimate at most 6 below it.
fn divide(
    x: &[u64],
    d: &Divisor<'_>,
    i: usize,
    hi: &mut [u64],
    lo: &mut [u64],
    s: &mut [u64],
    m: &mut impl Multiplier,
) -> (usize, usize) {
    let (dn, sh, qn) = (d.pn.len(), d.shift, d.qn());
    let (a, s) = s.split_at_mut(dn + qn);
    shl(a, x.get(sh..).unwrap_or(&[]), d.bits);
    hi.fill(0);
    let a1 = &a[dn..];
    let a1 = &a1[..trimmed_len(a1)];
    if !a1.is_empty() {
        // q ≈ floor(a1 * inv / β^qn). Keep `p` scoped so the second multiply reuses its
        // scratch.
        {
            let (p, s) = s.split_at_mut(a1.len() + qn + 1);
            m.mul_power(p, a1, 2 * i + 1, d.inv(), s);
            let q = &p[qn..];
            hi[..q.len()].copy_from_slice(q);
        }
        let ql = trimmed_len(hi);
        // `D = pn β^shift <= β^qn - 1`, so `β^(2 qn) / D > β^qn + 1`.
        // Even one below its floor gives `inv >= β^qn`; `a1 >= 1` then makes q positive.
        debug_assert!(ql > 0, "a nonzero high dividend gives a positive estimate");
        let quotient = &hi[..ql];
        // The remainder `A - q pn` is below `7 pn < β^(dn + 1)`, so it is also its own
        // residue modulo `β^L - 1` for `L >= dn + 2`. Same arguments as in
        // `divide_scratch_len`.
        match m.wrap_len(dn + 2, qn + dn) {
            Some(l) => {
                let (w, s) = s.split_at_mut(l);
                let (r, s) = s.split_at_mut(l);
                m.mul_power_wrapped(w, quotient, 2 * i, d.pn, s);
                fold_wrapped(r, a);
                sub_wrapped(r, w);
                canonical(r);
                let (keep, rest) = r.split_at(l.min(a.len()));
                debug_assert!(rest.iter().all(|&v| v == 0), "the remainder is too large");
                a.fill(0);
                a[..keep.len()].copy_from_slice(keep);
            }
            None => {
                let (qp, s) = s.split_at_mut(ql + dn);
                m.mul_power(qp, quotient, 2 * i, d.pn, s);
                let borrow = sub_assign(a, qp);
                debug_assert!(!borrow, "the quotient estimate is too large");
            }
        }
    }
    let mut fixes = 0;
    while ge(a, d.pn) {
        fixes += 1;
        debug_assert!(fixes <= 6, "more than 6 corrections");
        sub_assign(a, d.pn);
        add_assign(hi, &[1]);
    }
    // lo = (A >> bits) β^shift + x mod β^shift. The remainder is below `pn`.
    let low = &x[..sh.min(x.len())];
    let (low_out, high_out) = lo.split_at_mut(sh);
    let (copy_out, zero_out) = low_out.split_at_mut(low.len());
    copy_out.copy_from_slice(low);
    zero_out.fill(0);
    shr(high_out, &a[..dn], d.bits);
    (trimmed_len(hi), trimmed_len(lo))
}

/// Scratch limbs [`divide`] needs.
fn divide_scratch_len(d: &Divisor<'_>, m: &impl Multiplier) -> usize {
    let (dn, qn) = (d.pn.len(), d.qn());
    let estimate = (2 * qn + 1) + m.scratch_len(qn + 1);
    let full = (qn + dn) + m.scratch_len(qn);
    let wrapped = m
        .wrap_len(dn + 2, qn + dn)
        .map_or(0, |l| 2 * l + m.wrapped_scratch_len(l, qn));
    (dn + qn) + estimate.max(full).max(wrapped)
}

/// `a = (a - b) mod (β^L - 1)`, for `a` and `b` of `L` limbs in `[0, β^L - 1]`.
fn sub_wrapped(a: &mut [u64], b: &[u64]) {
    // On a borrow the difference wrapped by `β^L`, one more than the modulus; it is at
    // least one, so taking that one back does not borrow again.
    if sub_assign(a, b) {
        let borrow = sub_assign(a, &[1]);
        debug_assert!(!borrow);
    }
}

/// Replaces `β^L - 1`, the other representative of zero modulo `β^L - 1`, by zero.
fn canonical(a: &mut [u64]) {
    if a.iter().all(|&v| v == u64::MAX) {
        a.fill(0);
    }
}

/// Where the digits go: `buf[pos..]`.
pub(crate) struct Out<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl Out<'_> {
    fn take(&mut self, n: usize) -> Result<&mut [u8], BufferTooSmall> {
        let end = self.pos.checked_add(n).ok_or(BufferTooSmall)?;
        let s = self.buf.get_mut(self.pos..end).ok_or(BufferTooSmall)?;
        self.pos = end;
        Ok(s)
    }
}

/// What every [`node`] of one encode shares: the divisors by level, and the largest leaf.
struct Tree<'a> {
    divs: &'a [Divisor<'a>],
    leaf: usize,
}

/// Writes the digits of `x < BASE^n`: exactly `10 n` of them if `pad`, else without
/// leading zeros. Needs [`node_scratch_len`] limbs of `s`.
fn node<L: EncodeLeaf>(
    x: &[u64],
    n: usize,
    pad: bool,
    t: &Tree<'_>,
    out: &mut Out<'_>,
    s: &mut [u64],
    m: &mut impl Multiplier,
) -> Result<(), BufferTooSmall> {
    if n <= t.leaf {
        return L::encode(x, n, pad, out);
    }
    if x.is_empty() {
        if pad {
            out.take(10 * n)?.fill(b'1');
        }
        return Ok(());
    }
    // `divs[0].exp <= leaf < n`, so `i` exists, and the next power is at least `n`, so
    // `x < BASE^(2 exp)`.
    let end = t.divs.partition_point(|d| d.exp < n);
    let (d, _) = t.divs[..end].split_last().expect("a divisor below n");
    let i = end - 1;
    let qn = d.qn();
    let (hi, s) = s.split_at_mut(qn + 1);
    let (lo, s) = s.split_at_mut(qn);
    let (hn, ln) = divide(x, d, i, hi, lo, s, m);
    let lo = &lo[..ln];
    if !pad && hn == 0 {
        return node::<L>(lo, d.exp, false, t, out, s, m);
    }
    node::<L>(&hi[..hn], n - d.exp, pad, t, out, s, m)?;
    node::<L>(lo, d.exp, true, t, out, s, m)
}

/// Scratch limbs [`node`] needs for any node, by induction on the levels: a node at level
/// `i` holds `hi` and `lo` while it divides or while its children, at lower levels, run.
fn node_scratch_len(divs: &[Divisor<'_>], m: &impl Multiplier) -> usize {
    divs.iter().fold(0, |below, d| {
        2 * d.qn() + 1 + divide_scratch_len(d, m).max(below)
    })
}

/// The big-endian bytes of `x < BASE^n` without leading zeros, in `buf`, which needs
/// `8 n` bytes: `x < 2^(64 n)`, so it has at most `n` limbs.
fn be_bytes<'a>(x: &[u64], buf: &'a mut [u8]) -> &'a [u8] {
    let bytes = &mut buf[..8 * x.len()];
    for (b, l) in bytes.as_rchunks_mut::<8>().1.iter_mut().rev().zip(x) {
        *b = l.to_be_bytes();
    }
    split_zeros(bytes).1
}

#[cfg(any(
    test,
    feature = "__internals",
    kani,
    all(
        feature = "cache",
        any(
            all(
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            ),
            all(target_arch = "x86_64", target_feature = "sse2")
        )
    )
))]
mod matrix_leaf {
    use super::{EncodeLeaf, Out, be_bytes};
    use crate::BufferTooSmall;
    use crate::common::store_low_le;
    use crate::encode::matrix;

    /// The largest matrix leaf in chunks: at most `8 MATRIX_LEAF` bytes, `encode_matrix`'s
    /// cap. Horner leaves keep `LEAF`, which sizes their stack buffers.
    pub(crate) const MATRIX_LEAF: usize = 1024;

    pub(crate) struct MatrixLeaf;

    impl EncodeLeaf for MatrixLeaf {
        const MAX: usize = MATRIX_LEAF;
        const NAME: &'static str = "Matrix";

        #[inline(always)]
        fn encode(x: &[u64], n: usize, pad: bool, out: &mut Out<'_>) -> Result<(), BufferTooSmall> {
            leaf_matrix(x, n, pad, out)
        }
    }

    /// `node` for `n <= MATRIX_LEAF` by `encode_matrix`'s conversion. Its frame holds the
    /// matrix's scratch and the bytes, about 38 KiB, which every level of `node`'s recursion
    /// would carry if this were inlined.
    // A stack-depth guard: LLVM keeps this out of line anyway (M5, x86-64, Wasm).
    #[inline(never)]
    fn leaf_matrix(
        x: &[u64],
        n: usize,
        pad: bool,
        out: &mut Out<'_>,
    ) -> Result<(), BufferTooSmall> {
        let mut bytes = [0u8; 8 * MATRIX_LEAF];
        let mut scratch = matrix::Scratch::new();
        let cols = matrix::columns(be_bytes(x, &mut bytes), &mut scratch);
        let Some((&top, rest)) = cols.split_last() else {
            if pad {
                out.take(10 * n)?.fill(b'1');
            }
            return Ok(());
        };
        let top = matrix::four_digits(top);
        // Characters the top column gives: without its leading zero digits, or with `pad` as
        // many as make `10 n` in all. `x < 58^(10 n)`, so the other columns hold fewer than
        // `10 n` characters, and any top digits past `10 n` are zero.
        let lead = match pad {
            true => 10 * n - 4 * rest.len(),
            false => 4 - top.iter().take_while(|&&c| c == b'1').count(),
        };
        let (head, body) = out.take(lead + 4 * rest.len())?.split_at_mut(lead);
        if lead <= 4 {
            debug_assert!(top[..4 - lead].iter().all(|&c| c == b'1'), "x >= BASE^n");
            // The head holds at most four trailing digits; keep their byte order on any host.
            let digits = u64::from(u32::from_le_bytes(top));
            store_low_le(head, digits >> (8 * (4 - lead)));
        } else {
            head[..lead - 4].fill(b'1');
            head[lead - 4..].copy_from_slice(&top);
        }
        matrix::column_digits(rest, body.as_chunks_mut::<4>().0);
        Ok(())
    }
}

#[cfg(any(
    test,
    feature = "__internals",
    kani,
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
mod horner {
    use super::{EncodeLeaf, Out, be_bytes};
    use crate::BufferTooSmall;
    use crate::dc::LEAF;
    use crate::encode::{batched::Limbs, ten_digits};

    pub(crate) struct HornerLeaf;

    impl EncodeLeaf for HornerLeaf {
        const MAX: usize = LEAF;
        const NAME: &'static str = "Horner";

        #[inline(always)]
        fn encode(x: &[u64], n: usize, pad: bool, out: &mut Out<'_>) -> Result<(), BufferTooSmall> {
            leaf(x, n, pad, out)
        }
    }

    /// `node` for `n <= LEAF`, with `Limbs` on the stack.
    // Zeroing only the scratch a leaf uses (`matrix::zeroed` prefixes of uninitialized
    // buffers: `8 x.len()` bytes and `n` slots, instead of 4 KiB here and 8 KiB in
    // `leaf_matrix`) was neutral: 0.97-1.02x in paired public encodes that reach the leaves,
    // while untouched cells moved as much or more (M5 and Zen 5, generic flags, 2026-11-08).
    fn leaf(x: &[u64], n: usize, pad: bool, out: &mut Out<'_>) -> Result<(), BufferTooSmall> {
        let mut bytes = [0u8; 8 * LEAF];
        let mut slots = [[0u8; 8]; LEAF];
        let mut limbs = Limbs {
            slots: &mut slots,
            len: 0,
            top: 0,
        };
        limbs.feed(be_bytes(x, &mut bytes));
        let Limbs { slots, len, top } = limbs;
        let stored = &slots[slots.len() - len..];
        let top_digits = ten_digits(top);
        let o = if pad {
            let o = out.take(10 * n)?;
            let used = if top == 0 { 0 } else { len + 1 };
            let (ones, o) = o.split_at_mut(10 * (n - used));
            ones.fill(b'1');
            if top == 0 {
                return Ok(());
            }
            o[..10].copy_from_slice(&top_digits);
            &mut o[10..]
        } else {
            if top == 0 {
                return Ok(());
            }
            let skip = top_digits.iter().take_while(|&&c| c == b'1').count();
            let o = out.take(10 - skip + 10 * len)?;
            o[..10 - skip].copy_from_slice(&top_digits[skip..]);
            &mut o[10 - skip..]
        };
        for (o, s) in o.as_chunks_mut::<10>().0.iter_mut().zip(stored) {
            o.copy_from_slice(&ten_digits(u64::from_ne_bytes(*s)));
        }
        Ok(())
    }
}

/// Writes to `x` (`n + 1` limbs) a value with `a x < β^(2n) <= a (x + 2)`, for `a` of `n`
/// limbs with its top bit set. Needs [`recip_scratch_len`]`(n)` limbs of `s`.
///
/// Brent and Zimmermann, Modern Computer Arithmetic, Algorithm 3.5 (ApproximateReciprocal):
/// the reciprocal `x_h` of the top `h` limbs, then one Newton step from it.
fn reciprocal(x: &mut [u64], a: &[u64], s: &mut [u64], m: &mut impl Multiplier) {
    let n = a.len();
    debug_assert!(x.len() == n + 1 && a[n - 1] >> 63 == 1);
    if n == 1 {
        let v = u128::MAX / a[0] as u128;
        (x[0], x[1]) = (v as u64, (v >> 64) as u64);
        return;
    }
    if n <= RECIP_BASECASE {
        // floor((β^(2n) - 1) / a), exactly.
        let u = &mut s[..2 * n + 1];
        u[..2 * n].fill(u64::MAX);
        u[2 * n] = 0;
        div_schoolbook(x, u, a);
        return;
    }
    let l = (n - 1) / 2;
    let (xh, s) = s.split_at_mut(n - l + 1);
    reciprocal(xh, &a[l..], s, m);
    // `a_h x_h < β^(2h) <= a_h (x_h + 2)` for the top `h` limbs `a_h` of `a`.
    newton(x, a, xh, s, m);
}

/// [`reciprocal`] of `a` (`n > RECIP_BASECASE` limbs, top bit set) from `y`, the
/// [`reciprocal`] of some `a'` of `h = n - (n - 1) / 2` limbs with
/// `(β^(2h) / a')^2 = 2^k β^(n+h) / a`: one square in place of the recursion.
///
/// `y < β^(2h) / a' <= y + 2`, so `x_h = floor(y^2 / 2^k)` is below `β^(n+h) / a` by less
/// than `4 (β^(n+h) / a) / (β^(2h) / a') + 1 < 4 (2 β^h) / β^h + 1 = 9`.
fn reciprocal_from_square(
    x: &mut [u64],
    a: &[u64],
    y: &[u64],
    k: usize,
    s: &mut [u64],
    m: &mut impl Multiplier,
) {
    let h = y.len() - 1;
    let (xh, s) = s.split_at_mut(h + 1);
    let (sq, rest) = s.split_at_mut(2 * h + 2);
    m.mul(sq, y, y, rest);
    let (sq, bits) = (&sq[k / 64..], (k % 64) as u32);
    // `x_h < 2 β^h`: nothing above its `h + 1` limbs is cut off.
    debug_assert!(
        sq.len() <= h + 1 || (sq[h + 1] >> bits == 0 && sq[h + 2..].iter().all(|&v| v == 0))
    );
    shr(xh, sq, bits);
    newton(x, a, xh, s, m);
}

/// The Newton step of [`reciprocal`]: writes `x` (`n + 1` limbs) from `x_h` (`h + 1` limbs,
/// `h = n - (n - 1) / 2`) with `β^(n+h) - 9 a < a x_h < β^(n+h) + 2 β^n`.
///
/// With `t = β^(n+h) - a x_h` in `(0, 9 a)` (after the first loop) and `l = n - h`,
/// `β^(2n) - t^2 / β^(2h) - a x_h / β^(2h - l) - a < a x <= β^(2n) - t^2 / β^(2h)`, and
/// the two middle terms are below `81 a / β` and `2 a / β`: so `a x < β^(2n) <= a (x + 2)`.
fn newton(x: &mut [u64], a: &[u64], xh: &mut [u64], s: &mut [u64], m: &mut impl Multiplier) {
    let n = a.len();
    let h = xh.len() - 1;
    let l = n - h;
    // t = a x_h. Padded divisors end in zero limbs; skip them.
    let (t, s) = s.split_at_mut(n + h + 1);
    let z = a.iter().take_while(|&&v| v == 0).count();
    t[..z].fill(0);
    m.mul(&mut t[z..], &a[z..], xh, s);
    // Each step takes `a >= β^n / 2` off: at most four.
    let mut steps = 0;
    while t[n + h] != 0 {
        steps += 1;
        debug_assert!(steps <= 4, "a x_h was not below β^(n+h) + 2 β^n");
        sub_assign(xh, &[1]);
        sub_assign(t, a);
    }
    // t = β^(n+h) - a x_h, in (0, 9 a), so `tm = t / β^l` has at most h + 1 limbs.
    negate(&mut t[..n + h]);
    let tm = &t[l..n + h];
    let tm = &tm[..trimmed_len(tm)];
    debug_assert!(tm.len() <= h + 1);
    // x = x_h β^l + floor(tm x_h / β^(2h - l)).
    x.fill(0);
    x[l..].copy_from_slice(xh);
    if !tm.is_empty() {
        let (u, s) = s.split_at_mut(tm.len() + h + 1);
        m.mul(u, tm, xh, s);
        let carry = add_assign(x, u.get(2 * h - l..).unwrap_or(&[]));
        debug_assert!(!carry);
    }
}

/// Scratch limbs [`reciprocal`] needs for `n` limbs, enough for [`reciprocal_from_square`]
/// too: its square needs less than [`newton`].
fn recip_scratch_len(n: usize, m: &impl Multiplier) -> usize {
    if n <= RECIP_BASECASE {
        return 2 * n + 1;
    }
    let h = n - (n - 1) / 2;
    let step = (n + h + 1) + m.scratch_len(n).max((2 * h + 2) + m.scratch_len(h + 1));
    (h + 1) + recip_scratch_len(h, m).max(step)
}

/// Knuth's Algorithm D: `q = u / v` and `u = u % v`, for `v` of `n >= 2` limbs with its
/// top bit set, `u` of `k + n + 1` limbs whose top limb is zero, and `q` of `k + 1` limbs.
fn div_schoolbook(q: &mut [u64], u: &mut [u64], v: &[u64]) {
    let n = v.len();
    let [.., v0, v1] = v else {
        panic!("schoolbook division needs at least two divisor limbs");
    };
    let (v1, v0) = (*v1 as u128, *v0 as u128);
    let q = &mut q[..u.len() - n];
    for (j, quotient) in q.iter_mut().enumerate().rev() {
        let window = &mut u[j..=j + n];
        let (high, low) = window.split_last_mut().expect("one high dividend limb");
        let [.., u0, u1] = low else {
            unreachable!("the window has as many limbs as the divisor");
        };
        let top = ((*high as u128) << 64) | *u1 as u128;
        let next = *u0 as u128;
        let mut qhat = top / v1;
        // qhat * v1 <= top, so the product fits and subtraction gives the exact remainder.
        let mut rhat = top - qhat * v1;
        // At most two steps make `qhat` exact or one too large.
        while qhat >> 64 != 0 || qhat * v0 > ((rhat << 64) | next) {
            qhat -= 1;
            rhat += v1;
            if rhat >> 64 != 0 {
                break;
            }
        }
        // Subtract qhat v from this n + 1 limb window.
        let (mut carry, mut borrow) = (0u64, false);
        for (u, &v) in low.iter_mut().zip(v) {
            let (lo, hi) = (qhat as u64).carrying_mul(v, carry);
            (*u, borrow) = u.borrowing_sub(lo, borrow);
            carry = hi;
        }
        let (top, b1) = high.overflowing_sub(carry);
        let (top, b2) = top.overflowing_sub(borrow as u64);
        *high = top;
        if b1 | b2 {
            // One too large: add `v` back.
            qhat -= 1;
            let mut c = false;
            for (u, &v) in low.iter_mut().zip(v) {
                (*u, c) = u.carrying_add(v, c);
            }
            *high = high.wrapping_add(c as u64);
        }
        *quotient = qhat as u64;
    }
}

/// `dst = src << bits` for `bits < 64`, zero-extended. The bits shifted out of `dst` must
/// be zero.
fn shl(dst: &mut [u64], src: &[u64], bits: u32) {
    dst.fill(0);
    if bits == 0 {
        dst[..src.len()].copy_from_slice(src);
        return;
    }
    let mut carry = 0;
    for (d, &v) in dst.iter_mut().zip(src) {
        *d = (v << bits) | carry;
        carry = v >> (64 - bits);
    }
    match dst.get_mut(src.len()) {
        Some(d) => *d = carry,
        None => debug_assert_eq!(carry, 0, "shifted out set bits"),
    }
}

/// `dst = src >> bits` for `bits < 64`, cut to `dst.len() <= src.len()` limbs.
fn shr(dst: &mut [u64], src: &[u64], bits: u32) {
    let low = &src[..dst.len()];
    for (j, (d, &v)) in dst.iter_mut().zip(low).enumerate() {
        let up = match (bits, src.get(j + 1)) {
            (0, _) | (_, None) => 0,
            (_, Some(&v)) => v << (64 - bits),
        };
        *d = (v >> bits) | up;
    }
}

/// `a >= b` for `a.len() >= b.len()`.
fn ge(a: &[u64], b: &[u64]) -> bool {
    let (lo, hi) = a.split_at(b.len());
    hi.iter().any(|&v| v != 0) || lo.iter().rev().cmp(b.iter().rev()) != Ordering::Less
}

/// `t = β^len - t` for `t != 0`.
fn negate(t: &mut [u64]) {
    let mut carry = true;
    for v in t {
        (*v, carry) = (!*v).overflowing_add(carry as u64);
    }
}

#[cfg(kani)]
mod verification {
    use super::*;
    use crate::common::BASE;

    struct Scalar;

    impl Multiplier for Scalar {
        fn scratch_len(&self, n: usize) -> usize {
            crate::mul::scratch_len(n)
        }

        fn mul(&mut self, out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
            crate::mul::mul_with(out, a, b, scratch, 0);
        }
    }

    /// Conditional estimate lemma: one full-width high limb and a two-limb
    /// reciprocal at least β. This does not prove reciprocal construction.
    #[kani::proof]
    #[kani::unwind(4)]
    fn nonzero_high_limb_has_positive_estimate() {
        let a1: [u64; 1] = kani::any();
        let inv: [u64; 2] = kani::any();
        kani::assume(a1[0] != 0 && inv[1] != 0);
        let mut product = [0; 3];
        let mut scratch = [0; 74];
        Scalar.mul_power(&mut product, &a1, 0, &inv, &mut scratch);
        let mut hi = [0; 2];
        hi.copy_from_slice(&product[1..]);
        assert!(trimmed_len(&hi) > 0);
    }

    /// Exactly two significant high limbs, with a three-limb reciprocal at least β².
    // Open obligation: the full-width Z3 query exceeds its 60-second budget.
    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(z3)]
    fn two_high_limbs_have_positive_estimate() {
        let a1: [u64; 2] = kani::any();
        let inv: [u64; 3] = kani::any();
        kani::assume(a1[1] != 0 && inv[2] != 0);
        let mut product = [0; 5];
        let mut scratch = [0; 79];
        Scalar.mul_power(&mut product, &a1, 0, &inv, &mut scratch);
        let mut hi = [0; 3];
        hi.copy_from_slice(&product[2..]);
        assert!(trimmed_len(&hi) > 0);
    }

    /// Actual reciprocal base case for every normalized, full-width one-limb divisor.
    #[kani::proof]
    #[kani::unwind(3)]
    fn one_limb_reciprocal_has_lower_bound() {
        let a: [u64; 1] = kani::any();
        kani::assume(a[0] >> 63 == 1);
        let mut inv = [0; 2];
        let mut scratch = [0; 3];
        reciprocal(&mut inv, &a, &mut scratch, &mut Scalar);
        assert!(inv[1] >= 1);
    }

    /// Schoolbook reciprocal and inv slicing for any normalized one-limb value
    /// with no zero-limb shift, not only a literal power of BASE; no prior square.
    // Open obligation: SMT lowering fails; the SAT query exceeds 60 seconds.
    #[kani::proof]
    #[kani::unwind(8)]
    #[kani::solver(cadical)]
    fn one_limb_divisor_inverse_has_lower_bound() {
        let limbs: [u64; 1] = kani::any();
        kani::assume(limbs[0] >> 63 == 1);
        let p = Power {
            exp: 1,
            limbs: &limbs,
            shift: 0,
        };
        let mut scratch = [0; 96];
        let mut data = [0; 4];
        let d = Divisor::new(&p, None, &mut data, &mut scratch, &mut Scalar);
        assert!(d.inv()[d.qn()] >= 1);
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn barrett_divide_one_base_power_is_exact() {
        let x: [u64; 2] = kani::any();
        let value = x[0] as u128 | (x[1] as u128) << 64;
        kani::assume(value < BASE as u128 * BASE as u128);
        let p = Power {
            exp: 1,
            limbs: &[BASE],
            shift: 0,
        };
        let mut scratch = [0; 96];
        let mut data = [0; 4];
        let mut m = Scalar;
        let d = Divisor::new(&p, None, &mut data, &mut scratch, &mut m);
        let (mut hi, mut lo) = ([0; 2], [0; 1]);
        let (hn, ln) = divide(&x, &d, 0, &mut hi, &mut lo, &mut scratch, &mut m);
        assert!(hn <= 1 && ln <= 1 && hi[1] == 0 && lo[0] < BASE);
        assert_eq!(hi[0] as u128 * BASE as u128 + lo[0] as u128, value);
    }
}

#[cfg(test)]
mod tests {
    use super::internals::encode;
    use super::*;
    use crate::dc::{Karatsuba, LEAF};
    use crate::encode::encode_batched;
    use crate::mul;
    use crate::ntt::{Kernels, Ntt};
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    #[test]
    #[should_panic(expected = "value is too short for divide and conquer")]
    fn normalized_encoder_rejects_single_leaf_values() {
        encode_parts::<HornerLeaf>(0, &[1], &mut [0; 2], &mut Karatsuba, 1).unwrap();
    }

    /// `load` matches a byte fold over `rchunks(8)` for every short head length.
    #[test]
    fn load_matches_byte_fold() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(31);
        for limbs in [0, 1, 2, 3, 7, 16, 129] {
            for head in 0..8 {
                let mut x = vec![0; 8 * limbs + head];
                if x.is_empty() {
                    continue;
                }
                rng.fill_bytes(&mut x);
                x[0] |= 1;
                let fold: Vec<u64> = x
                    .rchunks(8)
                    .map(|c| c.iter().fold(0, |v, &b| (v << 8) | b as u64))
                    .collect();
                let (got, _) = load(&x, 0, usize::MAX).unwrap();
                assert_eq!(got, fold, "{limbs} limbs, {head} head bytes");
            }
        }
    }

    fn product(a: &[u64], b: &[u64]) -> Vec<u64> {
        let mut out = vec![0; a.len() + b.len()];
        mul::mul(
            &mut out,
            a,
            b,
            &mut vec![0; mul::scratch_len(a.len().max(b.len()))],
        );
        out
    }

    #[test]
    fn canonical_preserves_nonzero_residues() {
        for len in [1, 2, 7] {
            let mut zero = vec![u64::MAX; len];
            canonical(&mut zero);
            assert_eq!(zero, vec![0; len]);
            for at in 0..len {
                let mut near = vec![u64::MAX; len];
                near[at] -= 1;
                let want = near.clone();
                canonical(&mut near);
                assert_eq!(near, want);
            }
        }
    }

    /// Every division window must preserve the exact quotient and remainder.
    #[test]
    fn schoolbook_recovers_quotient_and_remainder() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(39);
        for n in 2..=RECIP_BASECASE {
            for qn in [1, 2, 5] {
                for pattern in 0..3 {
                    let mut v: Vec<u64> = (0..n).map(|_| rng.next_u64()).collect();
                    let mut want_q: Vec<u64> = (0..qn).map(|_| rng.next_u64()).collect();
                    match pattern {
                        0 => {
                            v.fill(0);
                            v[n - 1] = 1 << 63;
                            want_q.fill(0);
                        }
                        1 => {
                            v.fill(u64::MAX);
                            want_q.fill(u64::MAX);
                        }
                        _ => v[n - 1] |= 1 << 63,
                    }
                    let mut want_r = v.clone();
                    sub_assign(&mut want_r, &[1]);
                    let mut u = product(&v, &want_q);
                    assert!(!add_assign(&mut u, &want_r));
                    u.push(0);
                    let mut q = vec![0; u.len() - n];
                    div_schoolbook(&mut q, &mut u, &v);
                    want_q.push(0);
                    assert_eq!(q, want_q, "n {n}, qn {qn}, pattern {pattern}");
                    assert_eq!(&u[..n], want_r, "n {n}, qn {qn}, pattern {pattern}");
                    assert!(u[n..].iter().all(|&limb| limb == 0));
                }
            }
        }
    }

    /// Karatsuba, with every product that may wrap wrapped modulo `β^(n + extra) - 1` by
    /// the default `mul_wrapped` (the full product, folded): lengths that are not powers
    /// of two, down to the least the callers allow.
    struct Wrap(usize);

    impl Multiplier for Wrap {
        fn scratch_len(&self, n: usize) -> usize {
            mul::scratch_len(n)
        }

        fn mul(&mut self, out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
            mul::mul(out, a, b, scratch);
        }

        fn wrap_len(&self, n: usize, _full: usize) -> Option<usize> {
            Some(n + self.0)
        }
    }

    /// The NTT with tables for products of up to `len` limbs. It wraps the products
    /// where a power-of-two cyclic transform is shorter.
    fn ntt(len: usize) -> Ntt {
        let mut m = Ntt::new_owned(Kernels::best());
        m.prepare(len);
        m
    }

    /// `a x < β^(2n) <= a (x + 2)` for random and extreme divisors, around the base case,
    /// with Karatsuba and the NTT.
    #[test]
    fn reciprocal_bounds() {
        let mut lens: Vec<usize> = (1..=70).collect();
        lens.extend([127, 128, 129, 255, 256, 500, 1000, 2049]);
        check_reciprocals(&lens, &mut Karatsuba);
        check_reciprocals(&lens, &mut ntt(8192));
    }

    /// The largest normalized divisor gives the smallest reciprocal: either
    /// `β^n` or `β^n + 1` satisfies its two-unit approximation bound.
    #[test]
    fn reciprocal_lower_boundary() {
        for n in [1, 2, RECIP_BASECASE, RECIP_BASECASE + 1, 33] {
            let a = vec![u64::MAX; n];
            let mut x = vec![0; n + 1];
            let mut s = vec![0; recip_scratch_len(n, &Karatsuba)];
            reciprocal(&mut x, &a, &mut s, &mut Karatsuba);
            assert_eq!(x[n], 1, "n {n}");
            assert!(x[1..n].iter().all(|&v| v == 0), "n {n}");
            assert!(x[0] <= 1, "n {n}");
            assert_reciprocal(&a, &x, &format!("lower boundary n {n}"));
        }
    }

    fn check_reciprocals(lens: &[usize], m: &mut impl Multiplier) {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(30);
        for &n in lens {
            let mut random: Vec<u64> = (0..n).map(|_| rng.next_u64()).collect();
            random[n - 1] |= 1 << 63;
            let mut min = vec![0; n];
            min[n - 1] = 1 << 63;
            let mut padded = random.clone();
            padded[..n / 3].fill(0);
            for a in [random, min, vec![u64::MAX; n], padded] {
                let mut x = vec![0xA5; n + 1];
                let mut s = vec![0x5A; recip_scratch_len(n, m)];
                reciprocal(&mut x, &a, &mut s, m);
                assert_reciprocal(&a, &x, &n.to_string());
            }
        }
    }

    /// `a x < β^(2n) <= a (x + 2)` for `a` of `n` limbs.
    fn assert_reciprocal(a: &[u64], x: &[u64], what: &str) {
        let n = a.len();
        let ax = product(a, x);
        // β^(2n) is a one at limb 2n.
        assert!(ax[2 * n..].iter().all(|&v| v == 0), "{what}: a x >= β^(2n)");
        let mut x2 = x.to_vec();
        x2.push(0);
        add_assign(&mut x2, &[2]);
        let ax2 = product(a, &x2);
        assert!(
            ax2[2 * n..].iter().any(|&v| v != 0),
            "{what}: a (x + 2) < β^(2n)"
        );
    }

    /// Knuth D's add-back, which the reciprocals of the powers of 58 that the fuzz targets
    /// reach never take: for `u = β^3` and `v = 2^63 β^2 + β - 1`, the top limbs give
    /// `qhat = 2`, the second limb of `v` is zero so the estimate stays, and the quotient is 1.
    #[test]
    fn div_schoolbook_adds_back() {
        let v = [u64::MAX, 0, 1 << 63];
        let mut u = [0, 0, 0, 1, 0];
        let mut q = [0xA5; 2];
        div_schoolbook(&mut q, &mut u, &v);
        assert_eq!(q, [1, 0]);
        // β^3 - v = (2^63 - 1) β^2 + (β - 1) β + 1.
        assert_eq!(u, [1, u64::MAX, (1 << 63) - 1, 0, 0]);
    }

    /// The divisors of a table, each from the one below with exactly the scratch it needs,
    /// with the bounds of their reciprocals checked.
    fn divisors<'a>(
        unit: usize,
        levels: usize,
        storage: &'a mut Vec<u64>,
        m: &mut impl Multiplier,
    ) -> Vec<Divisor<'a>> {
        let mut table = vec![0; table_len(unit, levels)];
        let e = unit << (levels - 1);
        let mut s = vec![0x5A; m.scratch_len(e).max(divisor_scratch_len(full(e) + 1, m))];
        let powers = powers(unit, levels, &mut table, &mut s, m, false);
        storage.resize(
            powers[..levels].iter().map(Divisor::storage_len).sum(),
            0xA5,
        );
        let mut data = &mut storage[..];
        let mut divs: Vec<Divisor<'_>> = Vec::with_capacity(levels);
        for (i, p) in powers[..levels].iter().enumerate() {
            let s = &mut s[..divisor_scratch_len(p.limbs.len() + p.shift + 1, m)];
            let slot;
            (slot, data) = data.split_at_mut(Divisor::storage_len(p));
            let d = Divisor::new(p, divs.last(), slot, s, m);
            // `pn β^shift`, then with one more zero limb.
            let mut a = vec![0; d.shift];
            a.extend_from_slice(d.pn);
            assert_reciprocal(&a, d.inv(), &format!("unit {unit}, level {i}, inv"));
            a.insert(0, 0);
            assert_reciprocal(&a, d.recip, &format!("unit {unit}, level {i}"));
            divs.push(d);
        }
        divs
    }

    #[test]
    fn pooled_divisors_use_exact_storage() {
        const GUARD: u64 = 0xA5A5_A5A5_A5A5_A5A5;
        for unit in [1, 2, 7, 16, 255, 256, 257] {
            let levels = 4;
            let mut m = Karatsuba;
            let mut table = vec![0; table_len(unit, levels)];
            let mut s = vec![GUARD; m.scratch_len(unit << (levels - 1))];
            let powers = powers(unit, levels, &mut table, &mut s, &mut m, false);
            let len: usize = powers[..levels].iter().map(Divisor::storage_len).sum();
            let mut storage = vec![GUARD; len + 2];
            let start = storage.as_ptr().addr() + size_of::<u64>();
            {
                let mut data = &mut storage[1..len + 1];
                let mut divs = Vec::with_capacity(levels);
                let mut used = 0;
                for p in &powers[..levels] {
                    let slot;
                    (slot, data) = data.split_at_mut(Divisor::storage_len(p));
                    let n = p.limbs.len() + p.shift + 1;
                    let count = divisor_scratch_len(n, &m);
                    let mut scratch = vec![GUARD; count + 2];
                    let d = Divisor::new(p, divs.last(), slot, &mut scratch[1..count + 1], &mut m);
                    assert_eq!(d.pn.as_ptr().addr(), start + used * size_of::<u64>());
                    assert_eq!(
                        d.recip.as_ptr().addr(),
                        start + (used + d.pn.len()) * size_of::<u64>()
                    );
                    assert_eq!(d.recip.len(), n + 1);
                    assert_ne!(d.pn.last().unwrap() >> 63, 0);
                    assert_eq!((scratch[0], scratch[count + 1]), (GUARD, GUARD));
                    let mut a = vec![0; d.shift + 1];
                    a.extend_from_slice(d.pn);
                    assert_reciprocal(&a, d.recip, &format!("pooled unit {unit}, exp {}", d.exp));
                    used += d.pn.len() + d.recip.len();
                    divs.push(d);
                }
                assert!(data.is_empty());
                assert_eq!(used, len);
            }
            assert_eq!((storage[0], storage[len + 1]), (GUARD, GUARD));
        }
    }

    /// Owns multiplication scratch, as external backends may, so encoding gets the
    /// minimum linear scratch contract while prepared slices are checked by address.
    struct PreparedChecked {
        len: Option<usize>,
        prepared: Vec<(usize, usize, usize)>,
        uses: usize,
        wrapped: bool,
    }

    impl PreparedChecked {
        fn check_power(&mut self, i: usize, b: &[u64], len: usize) {
            if let Some(&(addr, limbs, bound)) = self.prepared.get(i) {
                assert_eq!(
                    (b.as_ptr().addr(), b.len()),
                    (addr, limbs),
                    "power {i} moved"
                );
                assert!(len <= bound, "power {i} product exceeds prepared bound");
                self.uses += 1;
            }
        }
    }

    impl Multiplier for PreparedChecked {
        fn prepare(&mut self, len: usize) {
            assert_eq!(self.len.replace(len), None);
        }

        fn scratch_len(&self, n: usize) -> usize {
            n
        }

        fn mul(&mut self, out: &mut [u64], a: &[u64], b: &[u64], s: &mut [u64]) {
            assert_eq!(out.len(), a.len() + b.len());
            assert!(out.len() <= self.len.unwrap());
            assert!(s.len() >= self.scratch_len(a.len().max(b.len())));
            let mut scratch = vec![0; mul::scratch_len(a.len().max(b.len()))];
            mul::mul_with(out, a, b, &mut scratch, 0);
        }

        fn prepare_power(&mut self, i: usize, b: &[u64], len: usize) {
            assert_eq!(i, self.prepared.len());
            assert!(b.len() <= len);
            self.prepared.push((b.as_ptr().addr(), b.len(), len));
        }

        fn mul_power(&mut self, out: &mut [u64], a: &[u64], i: usize, b: &[u64], s: &mut [u64]) {
            self.check_power(i, b, out.len());
            self.mul(out, a, b, s);
        }

        fn wrap_len(&self, n: usize, _full: usize) -> Option<usize> {
            self.wrapped.then_some(n)
        }

        fn mul_power_wrapped(
            &mut self,
            out: &mut [u64],
            a: &[u64],
            i: usize,
            b: &[u64],
            s: &mut [u64],
        ) {
            self.check_power(i, b, a.len() + b.len());
            let (p, s) = s.split_at_mut(a.len() + b.len());
            self.mul(p, a, b, s);
            fold_wrapped(out, p);
        }
    }

    #[test]
    fn pooled_divisors_preserve_prepared_operands() {
        for wrapped in [false, true] {
            for len in [257, 513, 2049, 8193] {
                let patterned: Vec<u8> = (0..len).map(|i| (i * 73 + 19) as u8).collect();
                for mut data in [patterned, vec![0xFF; len]] {
                    data[..3].fill(0);
                    data[len / 4..len / 2].fill(0);
                    let want = bs58::encode(&data).into_string();
                    let mut output = vec![0xA5; want.len() + 7];
                    let mut m = PreparedChecked {
                        len: None,
                        prepared: Vec::new(),
                        uses: 0,
                        wrapped,
                    };
                    assert_eq!(
                        encode_tuned(&data, &mut output, &mut m, 0, 7, Leaves::Horner),
                        Ok(want.len())
                    );
                    assert_eq!(&output[..want.len()], want.as_bytes());
                    assert!(output[want.len()..].iter().all(|&v| v == 0xA5));
                    assert!(!m.prepared.is_empty() && m.uses > 0);
                }
            }
        }
    }

    /// Single-level encodes (`levels == 1`) split at the root divisor into two leaves
    /// without preparing any child powers or allocating child node scratch, including when
    /// `hn == 0` (the value fits below `BASE^root.exp` even though `n > leaf`).
    #[test]
    fn single_level_encode_and_zero_high_root_half() {
        // Leaf = 7 chunks (~51 bytes). Pick sizes that hit `levels == 1` (`8..=14` chunks)
        // across both nonzero and zero root quotients, with Karatsuba and wrapped multipliers.
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(41);
        for len in [55, 60, 70, 85, 100] {
            let mut random = vec![0u8; len];
            rng.fill_bytes(&mut random);
            random[0] |= 1;
            let mut low_top = vec![0u8; len];
            low_top[0] = 1;
            for data in [random, vec![0xFF; len], low_top] {
                let want = bs58::encode(&data).into_string();
                for wrapped in [false, true] {
                    let mut got = vec![0xAA; want.len() + 5];
                    let mut m = PreparedChecked {
                        len: None,
                        prepared: Vec::new(),
                        uses: 0,
                        wrapped,
                    };
                    assert_eq!(
                        encode_tuned(&data, &mut got, &mut m, 0, 7, Leaves::Horner),
                        Ok(want.len()),
                        "len {len}, wrapped {wrapped}"
                    );
                    assert_eq!(&got[..want.len()], want.as_bytes());
                    assert!(got[want.len()..].iter().all(|&b| b == 0xAA));
                    assert!(m.prepared.is_empty());
                    assert_eq!(m.uses, 0);
                }
            }
        }
    }

    /// The reciprocals of tables of many units, so many shifts between levels, where the
    /// square of the one below starts each.
    #[test]
    fn reciprocals_from_squares() {
        let mut storage = Vec::new();
        for unit in (1..=150).chain([255, 256, 257, 1000]) {
            divisors(unit, 4, &mut storage, &mut Karatsuba);
        }
        divisors(1000, 4, &mut storage, &mut ntt(1 << 14));
    }

    /// `x = hi P + lo` with `lo < P`, for every level of a real table and random,
    /// all-ones and short `x`, with plain and wrapped products.
    #[test]
    fn divide_splits() {
        check_divisions(&mut Karatsuba);
        check_divisions(&mut Wrap(0));
        check_divisions(&mut Wrap(3));
        check_divisions(&mut ntt(1 << 15));
    }

    /// At `A = β^dn`, `a1` first becomes nonempty. The normalized divisor is
    /// strictly between `β^dn / 2` and `β^dn`, so these nearby values have quotient 1.
    #[test]
    fn divide_at_first_high_limb() {
        check_first_high_limb(&mut Karatsuba);
        check_first_high_limb(&mut Wrap(0));
    }

    fn check_first_high_limb(m: &mut impl Multiplier) {
        let mut storage = Vec::new();
        for unit in [1, 7, 16] {
            let divs = divisors(unit, 3, &mut storage, m);
            for (i, d) in divs.iter().enumerate() {
                assert!(d.inv()[d.qn()] >= 1);
                let mut power = vec![0; d.shift];
                power.extend_from_slice(d.pn);
                let mut unshifted = vec![0; power.len()];
                shr(&mut unshifted, &power, d.bits);
                let mut boundary = vec![0; d.qn() + 1];
                if d.bits == 0 {
                    boundary[d.qn()] = 1;
                } else {
                    boundary[d.qn() - 1] = 1 << (64 - d.bits);
                }
                for offset in [-1, 0, 1] {
                    let mut x = boundary.clone();
                    match offset {
                        -1 => assert!(!sub_assign(&mut x, &[1])),
                        1 => assert!(!add_assign(&mut x, &[1])),
                        _ => {}
                    }
                    let mut want_lo = x.clone();
                    assert!(!sub_assign(&mut want_lo, &unshifted));
                    let (mut hi, mut lo) = (vec![0; d.qn() + 1], vec![0; d.qn()]);
                    let mut s = vec![0; divide_scratch_len(d, m)];
                    let (hn, ln) = divide(&x, d, i, &mut hi, &mut lo, &mut s, m);
                    assert_eq!(&hi[..hn], &[1], "unit {unit}, level {i}, offset {offset}");
                    assert_eq!(&lo[..ln], &want_lo[..trimmed_len(&want_lo)]);
                }
            }
        }
    }

    fn check_divisions(m: &mut impl Multiplier) {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(31);
        let (unit, levels) = split_unit_leaf(20_000, LEAF);
        let mut table = vec![0; table_len(unit, levels)];
        let mut s = vec![0; m.scratch_len(unit << (levels - 1))];
        let powers = powers(unit, levels, &mut table, &mut s, m, false);
        let mut storage = Vec::new();
        let divs = divisors(unit, levels, &mut storage, m);
        for (i, (p, d)) in powers.iter().zip(&divs).enumerate() {
            let mut power = vec![0; p.shift];
            power.extend_from_slice(p.limbs);
            // Below `β^(2 len - 2) <= P^2`.
            let len = 2 * power.len() - 2;
            let random: Vec<u64> = (0..len).map(|_| rng.next_u64()).collect();
            let mut max = product(&power, &power);
            sub_assign(&mut max, &[1]);
            let max = max[..trimmed_len(&max)].to_vec();
            for x in [
                random,
                max,
                vec![7],
                vec![],
                p.limbs.to_vec(),
                power.clone(),
            ] {
                let (mut hi, mut lo) = (vec![0; d.qn() + 1], vec![0; d.qn()]);
                let mut ds = vec![0; divide_scratch_len(d, m)];
                let (hn, ln) = divide(&x, d, i, &mut hi, &mut lo, &mut ds, m);
                assert!(
                    ln < power.len() || !ge(&lo[..ln], &power),
                    "level {i}: lo >= P"
                );
                let mut back = product(&hi[..hn], &power);
                back.resize(back.len().max(ln) + 1, 0);
                add_assign(&mut back, &lo[..ln]);
                let bl = trimmed_len(&back);
                assert!(
                    back[..bl] == x[..trimmed_len(&x)],
                    "level {i}: hi P + lo != x"
                );
            }
        }
    }

    /// Whole encodes with every product that may wrap wrapped, against Karatsuba.
    #[test]
    fn wrapped_encodes() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(33);
        for len in [6000, 40_000, 150_001] {
            let mut data = vec![0u8; len];
            rng.fill_bytes(&mut data);
            for data in [data, vec![0xFF; len]] {
                let mut want = vec![0; crate::encode::max_encoded_len(len)];
                let n = encode(&data, &mut want).unwrap();
                for extra in [0, 1, 9] {
                    let mut got = vec![0; want.len()];
                    let m = &mut Wrap(extra);
                    assert_eq!(
                        encode_tuned(&data, &mut got, m, 0, 32, Leaves::Horner),
                        Ok(n),
                        "{len}, {extra}"
                    );
                    assert!(got[..n] == want[..n], "{len} bytes, L = n + {extra}");
                }
            }
        }
    }

    /// Whole encodes with Horner leaves of 1 to `LEAF` chunks and matrix leaves of 1 to
    /// `MATRIX_LEAF` against `encode_batched`: padded leaves whose top column holds fewer
    /// than four of their digits, or all of them with '1's before, unpadded top leaves,
    /// and zero leaves. Both buffers start as 0xAA, so this also checks that nothing is
    /// written past the result.
    #[test]
    fn leaf_kinds_and_sizes() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(34);
        for len in [5000, 30_001, 120_000] {
            let mut random = vec![0u8; len];
            rng.fill_bytes(&mut random);
            let mut runs = random.clone();
            runs[len / 5..len / 2].fill(0);
            for data in [
                random,
                vec![0xFF; len],
                runs,
                [vec![0; 2], vec![0xFF; len]].concat(),
            ] {
                let mut want = vec![0xAA; crate::encode::max_encoded_len(data.len())];
                let n = encode_batched(&data, &mut want);
                let both = [1, 2, 3, 7, 32, 96, 255, LEAF].into_iter();
                let both = both.flat_map(|l| [(l, Leaves::Horner), (l, Leaves::Matrix)]);
                let matrix = [LEAF + 1, 512, MATRIX_LEAF].map(|l| (l, Leaves::Matrix));
                for (leaf, kind) in both.chain(matrix) {
                    let mut got = vec![0xAA; want.len()];
                    let r = encode_tuned(&data, &mut got, &mut Karatsuba, 0, leaf, kind);
                    assert_eq!(r, n, "{len} bytes, leaf {leaf}, {kind:?}");
                    assert!(got == want, "{len} bytes, leaf {leaf}, {kind:?}");
                }
            }
        }
    }

    /// Each leaf kind at `n` up to its largest, against the exact text: `BASE^n - 1`, which
    /// needs the most limbs, bytes and stored `Limbs` slots of `n` chunks (`10 n` 'z's),
    /// `BASE^(n - 1)`, one and zero, padded or not. The output starts as 0xAA, so this
    /// also checks that nothing is written past the text.
    #[test]
    fn leaf_bounds() {
        let ns = [1, 2, 3, 31, 32, 33, 95, 96, 97, 255, LEAF, LEAF + 1, 768];
        for (kind, max) in [(Leaves::Horner, LEAF), (Leaves::Matrix, MATRIX_LEAF)] {
            // `power = BASE^n` after step `n`.
            let mut power = vec![1u64];
            for n in 1..=max {
                let below = power.clone();
                let mut carry = 0;
                for l in &mut power {
                    let t = *l as u128 * crate::common::BASE as u128 + carry;
                    (*l, carry) = (t as u64, t >> 64);
                }
                if carry != 0 {
                    power.push(carry as u64);
                }
                if n != max && !ns.contains(&n) {
                    continue;
                }
                let mut full = power.clone();
                sub_assign(&mut full, &[1]);
                full.truncate(trimmed_len(&full));
                let below_text = [b"2".as_slice(), &vec![b'1'; 10 * (n - 1)]].concat();
                check_leaf(kind, n, &full, &vec![b'z'; 10 * n]);
                check_leaf(kind, n, &below, &below_text);
                check_leaf(kind, n, &[1], b"2");
                check_leaf(kind, n, &[], b"");
            }
        }
    }

    #[test]
    fn matrix_leaf_short_heads() {
        for (n, text) in [
            (1, "2"),
            (1, "2z"),
            (1, "2zA"),
            (1, "2zA9"),
            (1, "2zA9bC3dE"),
            (1, "2zA9bC3dEf"),
            (2, "2zA9bC3dEf4gH5iJ6"),
            (2, "2zA9bC3dEf4gH5iJ6k"),
            (2, "2zA9bC3dEf4gH5iJ6kL"),
            (2, "2zA9bC3dEf4gH5iJ6kLm"),
        ] {
            let bytes = bs58::decode(text).into_vec().unwrap();
            let limbs: Vec<u64> = bytes
                .rchunks(8)
                .map(|c| c.iter().fold(0, |v, &b| (v << 8) | u64::from(b)))
                .collect();
            for pad in [false, true] {
                let ones = if pad { 10 * n - text.len() } else { 0 };
                let want = [vec![b'1'; ones], text.as_bytes().to_vec()].concat();
                // Padded heads have width 2 or 4: 10*n - 4*body_columns.
                for capacity in [0, want.len() - 1, want.len(), want.len() + 1] {
                    let mut buf = vec![0xAA; capacity + 2];
                    let mut out = Out {
                        buf: &mut buf[1..1 + capacity],
                        pos: 0,
                    };
                    let result = matrix_leaf::MatrixLeaf::encode(&limbs, n, pad, &mut out);
                    let pos = out.pos;
                    let what = format!("{text}, pad {pad}, capacity {capacity}");
                    if capacity < want.len() {
                        assert_eq!(result, Err(BufferTooSmall), "{what}");
                        assert_eq!(pos, 0, "{what}");
                        assert!(buf.iter().all(|&b| b == 0xAA), "{what}");
                    } else {
                        assert_eq!(result, Ok(()), "{what}");
                        assert_eq!(pos, want.len(), "{what}");
                        assert_eq!(&buf[1..1 + pos], want, "{what}");
                        assert_eq!(buf[0], 0xAA, "{what}");
                        assert!(buf[1 + pos..].iter().all(|&b| b == 0xAA), "{what}");
                    }
                }
            }
        }
    }

    /// One leaf of `x < BASE^n`, padded or not, against its unpadded `text`.
    fn check_leaf(kind: Leaves, n: usize, x: &[u64], text: &[u8]) {
        for pad in [false, true] {
            let ones = if pad { 10 * n - text.len() } else { 0 };
            let want = [&vec![b'1'; ones], text].concat();
            let mut buf = vec![0xAA; 10 * n + 1];
            let mut out = Out {
                buf: &mut buf,
                pos: 0,
            };
            let r = match kind {
                Leaves::Horner => HornerLeaf::encode(x, n, pad, &mut out),
                Leaves::Matrix => matrix_leaf::MatrixLeaf::encode(x, n, pad, &mut out),
            };
            let what = format!("{kind:?} n {n}, {} limbs, pad {pad}", x.len());
            assert_eq!(r, Ok(()), "{what}");
            let pos = out.pos;
            assert!(buf[pos..].iter().all(|&b| b == 0xAA), "{what}");
            assert!(buf[..pos] == want, "{what}");
        }
    }
}
