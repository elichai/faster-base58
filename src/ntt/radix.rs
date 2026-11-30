//! Binary-to-base58 conversion by multiplication in the destination radix. A binary
//! split is free: recursively convert `hi` and `lo`, then form `hi * 256^k + lo` in
//! base 58^3. The powers and their transforms live for this conversion only.
//!
//! This is the multiplication-based radix conversion used, for example, by FLINT's
//! `radix_set_mpn`; it needs no reciprocals or approximate quotient corrections.

use alloc::vec::Vec;

use super::Kernels;
use super::tables::{MAX_LOG, PRIMES, Tables, Twiddles};
use crate::BufferTooSmall;
use crate::common::ALPHABET;

const BASE: u32 = 58u32.pow(3);
const LEAF_BYTES: usize = 64;
/// Products whose shorter operand has fewer digits than this use schoolbook
/// multiplication. Against 64, 32 took 0.97-0.99x the time from 64 KiB on Zen 5 and was
/// within 1.5% on M5; 128 was 2-10% slower on both.
const THRESHOLD: usize = 32;
/// Stack tile length for unbalanced schoolbook multiplication without heap scratch.
const SCHOOLBOOK_TILE: usize = 64;

// A transform has at most 2^23 coefficients. Each ordinary product coefficient
// sums at most 2^22 digit products; two primes therefore determine it exactly.
const MAX_COEFFICIENT: u64 = (1u64 << (MAX_LOG - 1)) * (BASE as u64 - 1).pow(2);
const _: () = assert!(MAX_COEFFICIENT < PRIMES[0].q as u64 * PRIMES[1].q as u64);
const _: () =
    assert!(MAX_COEFFICIENT + MAX_COEFFICIENT / (BASE as u64 - 1) + (BASE as u64) < u64::MAX);

#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ),
    all(target_arch = "x86_64", target_feature = "sse2"),
    target_arch = "wasm32"
))]
mod dispatch {
    use super::*;

    /// Returns `None` before allocating when the division tree is preferable or this
    /// backend's transform limit is exceeded.
    /// `input` has already had its `zeros` leading zero bytes removed.
    pub(in crate::ntt) fn try_encode(
        zeros: usize,
        input: &[u8],
        output: &mut [u8],
    ) -> Option<Result<usize, BufferTooSmall>> {
        if !(supported() && preferred(input.len())) {
            return None;
        }
        encode_with(zeros, input, output, Kernels::best())
    }

    #[cfg(all(feature = "check", feature = "alloc"))]
    pub(in crate::ntt) fn try_encode_staged(
        zeros: usize,
        end: usize,
        output: &mut [u8],
    ) -> Option<Result<usize, BufferTooSmall>> {
        if !(supported() && preferred(end - zeros)) {
            return None;
        }
        let digits = encode_value(zeros, &output[zeros..end], output.len(), Kernels::best())?;
        Some(digits.and_then(|digits| write(zeros, &digits, output)))
    }

    /// Whether this CPU runs the route. On x86 it requires AVX2 or AVX-512F.
    pub(super) fn supported() -> bool {
        core::cfg_select! {
            all(target_arch = "x86_64", target_feature = "sse2") => {
                crate::cpu::avx512f() || crate::cpu::avx2()
            },
            _ => true,
        }
    }

    pub(super) fn thresholds() -> (usize, usize) {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        {
            x86_thresholds(crate::cpu::avx512f())
        }
        #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
        {
            (MIN_BYTES, MIN_USED)
        }
    }

    #[cfg(any(test, all(target_arch = "x86_64", target_feature = "sse2")))]
    pub(super) const fn x86_thresholds(avx512f: bool) -> (usize, usize) {
        if avx512f {
            (MIN_BYTES, MIN_USED)
        } else {
            (16 << 10, 14)
        }
    }

    pub(super) fn preferred(bytes: usize) -> bool {
        let (min_bytes, min_used) = thresholds();
        preferred_with(bytes, min_bytes, min_used)
    }

    /// Select an input by its minimum size and root-transform utilization in sixteenths.
    pub(super) fn preferred_with(bytes: usize, min_bytes: usize, min_used: usize) -> bool {
        let Some((_, _, points)) = layout(bytes) else {
            return false;
        };
        bytes > min_bytes
            && crate::encode::max_encoded_len(bytes).div_ceil(3) * 16 >= points * min_used
    }

    /// The used fraction of the root transform that the route needs, in sixteenths. Full
    /// transforms waste work when heavily padded, and the balanced tree repeats roughly
    /// this padding ratio at each level. Natively it is 5/8, or 3/4 with `cache`, whose
    /// cached Matrix leaves speed up only the division tree. Same-binary sweeps
    /// (`benches/radix_tune.rs`, generic flags) put the crossover near 0.55 (M5) and 0.62
    /// (Zen 5) without `cache`, and near 0.7 on both with it. Not adopted: 7/8 forgoes
    /// 6-22% at 0.68-0.81 used; 9/16 loses 4-6% at 5 KiB (M5) and 4-25% on Zen 5; 5/8 with
    /// `cache` loses up to 13% (M5, 12 KiB). With `cache`, 3/4 still costs up to 3% at
    /// 13-14 KiB on M5.
    ///
    /// Wasm division trees keep Horner leaves under both policies, which therefore share
    /// one rule. Under V8 (M5, both policies alike) the scalar crossover is near 0.5: the
    /// route took 0.89-0.92x the division tree's time at 0.57 used (10 KiB-5 MiB) and
    /// 0.93-1.10x at 0.48-0.51; 5/8 forgoes the 0.57 cells. With `simd128` it took
    /// 0.59-0.91x at 0.48 used (8.5 KiB-8.5 MiB, rising with size), and less above.
    pub(super) const MIN_USED: usize = core::cfg_select! {
        all(target_arch = "wasm32", target_feature = "simd128") => 0,
        target_arch = "wasm32" => 9,
        feature = "cache" => 12,
        _ => 10,
    };

    /// The smallest input is larger on x86. On Zen 5 (IFMA Karatsuba in the division
    /// tree, `benches/radix_tune.rs`) this route took 1.23-2.54x the division tree's time
    /// at 4-16 KiB, and less from about 27 KiB. AVX-512 CPUs without IFMA are not measured.
    /// With NEON and on Wasm the encoders' `ENCODE_THRESHOLD` equals this, so the route
    /// replaces batched encoding. On M5 it took 0.95x the batched encoder's time at 3200
    /// bytes and 1.01x at 3072. Under V8 (M5) it took 0.97x the batched time at 768 bytes
    /// with `simd128` (0.83x at 896) and 0.97x at 3072 bytes without (0.84x at 3328); the
    /// division tree beats batched encoding only from about 3 KiB (`simd128`) and 4.3 KiB
    /// (scalar).
    pub(in crate::ntt) const MIN_BYTES: usize = core::cfg_select! {
        target_arch = "x86_64" => 27 << 10,
        all(target_arch = "wasm32", target_feature = "simd128") => 768,
        _ => 3072,
    };
}

#[cfg(any(
    test,
    all(
        any(not(feature = "cache"), feature = "__internals"),
        target_arch = "wasm32"
    )
))]
pub(super) use dispatch::MIN_BYTES;
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ),
    all(target_arch = "x86_64", target_feature = "sse2"),
    target_arch = "wasm32"
))]
pub(super) use dispatch::try_encode;
#[cfg(all(
    feature = "check",
    feature = "alloc",
    any(
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        all(target_arch = "x86_64", target_feature = "sse2"),
        target_arch = "wasm32"
    )
))]
pub(super) use dispatch::try_encode_staged;

fn layout(bytes: usize) -> Option<(usize, usize, usize)> {
    // This conservative byte limit also makes every sizing expression below fit
    // usize on 32-bit targets. The exact transform-length check follows it.
    if bytes > (1usize << MAX_LOG) * 2 {
        return None;
    }
    let (unit, levels) = crate::dc::split_unit_leaf(bytes, LEAF_BYTES);
    let points = if levels == 0 {
        8
    } else {
        let power_bytes = unit << (levels - 1);
        let digits = crate::encode::max_encoded_len(power_bytes).div_ceil(3);
        (2 * digits).max(8).next_power_of_two()
    };
    (points <= 1 << MAX_LOG).then_some((unit, levels, points))
}

pub(super) fn encode_with(
    zeros: usize,
    input: &[u8],
    output: &mut [u8],
    kernels: Kernels,
) -> Option<Result<usize, BufferTooSmall>> {
    let digits = encode_value(zeros, input, output.len(), kernels)?;
    Some(digits.and_then(|digits| write(zeros, &digits, output)))
}

// The digit workspace owns the result before the destination is written.
fn encode_value(
    zeros: usize,
    x: &[u8],
    output_capacity: usize,
    kernels: Kernels,
) -> Option<Result<Vec<u32>, BufferTooSmall>> {
    let (unit, levels, points) = layout(x.len())?;
    let minimum = if x.is_empty() {
        0
    } else {
        crate::encode::min_digits(crate::encode::bits(x))
    };
    if output_capacity
        .checked_sub(zeros)
        .is_none_or(|rem| rem < minimum)
    {
        return Some(Err(BufferTooSmall));
    }
    if levels == 0 {
        return Some(Ok(leaf(x)));
    }
    let log = points.ilog2().max(5);
    #[cfg(feature = "cache")]
    let shared = (log <= super::tables::cache::CACHE_MAX_LOG).then(|| Tables::cached(log));
    #[cfg(not(feature = "cache"))]
    let shared: Option<&Tables> = None;
    let owned;
    let tw = match shared {
        Some(tables) => &tables.tw[..2],
        None => {
            owned = Tables::twiddles::<2>(log);
            &owned
        }
    };
    let power_capacity = |bytes| crate::encode::max_encoded_len(bytes).div_ceil(3);
    // Product slots need their untrimmed length, even when the power loses a digit.
    let storage_len = power_capacity(unit)
        + (1..levels)
            .map(|i| 2 * power_capacity(unit << (i - 1)))
            .sum::<usize>();
    let spectrum_len = (0..levels - 1)
        .filter(|&i| power_capacity(unit << i) >= THRESHOLD)
        .map(|i| 2 * (2 * power_capacity(unit << i)).max(8).next_power_of_two())
        .sum::<usize>();
    // Children and power squares need at most points/2 transform points. After
    // both children finish, their spectra become the root's residue storage.
    let mut arena = vec![0; (spectrum_len + 3 * (points / 2)).max(3 * points)];
    let (spectra, work) = arena.split_at_mut(spectrum_len);
    let (residues, tmp) = work.split_at_mut(points);
    let mut arithmetic = Arithmetic {
        kernels,
        tw,
        residues,
        tmp,
    };
    let mut powers = [Power::default(); crate::dc::MAX_LEVELS];
    let mut storage = vec![0; storage_len];
    let mut spectrum_storage = spectra;
    let (seed, mut remaining) = storage.split_at_mut(power_capacity(unit));
    let mut bytes = [0; LEAF_BYTES + 1];
    bytes[0] = 1;
    let len = leaf_into(&bytes[..unit + 1], seed);
    let mut digits = &seed[..len];
    for (i, power) in powers[..levels].iter_mut().enumerate() {
        // The top power serves only the root; transforming it in work avoids storing it.
        let spectrum = if i + 1 < levels && digits.len() >= THRESHOLD {
            let len = 2 * (2 * digits.len()).max(8).next_power_of_two();
            let slot;
            (slot, spectrum_storage) = spectrum_storage.split_at_mut(len);
            Some(arithmetic.prepare(digits, slot))
        } else {
            None
        };
        *power = Power {
            bytes: unit << i,
            digits,
            spectrum,
        };
        if i + 1 < levels {
            let slot;
            (slot, remaining) = remaining.split_at_mut(2 * digits.len());
            let len = arithmetic.multiply_add(digits, digits, slot, 0, spectrum);
            digits = &slot[..len];
        } else {
            break;
        }
    }
    let powers = &powers[..levels];
    let leaf_cap = power_capacity(unit);
    let half = inplace_capacity(leaf_cap, &powers[..levels - 1]);
    let root_cap = inplace_capacity(leaf_cap, powers);
    let mut digits = vec![0; root_cap];
    let (root, smaller) = powers.split_last().expect("levels is nonzero");
    let power = root.digits;
    let (hi, lo) = x.split_at(x.len() - root.bytes);
    let (lo_buf, hi_buf) = digits.split_at_mut(half);
    let hi_len = convert(hi, smaller, leaf_cap, &mut arithmetic, hi_buf);
    let lo_len = convert(lo, smaller, leaf_cap, &mut arithmetic, lo_buf);
    let Arithmetic { kernels, tw, .. } = arithmetic;
    let (residues, tmp) = arena.split_at_mut(2 * points);
    let mut arithmetic = Arithmetic {
        kernels,
        tw,
        residues,
        tmp: &mut tmp[..points],
    };
    let len = arithmetic.multiply_add_inplace(&mut digits, half, hi_len, power, lo_len, None);
    digits.truncate(len);
    Some(Ok(digits))
}

#[derive(Clone, Copy, Default)]
struct Power<'a, 's> {
    bytes: usize,
    digits: &'a [u32],
    spectrum: Option<[&'s [i32]; 2]>,
}

struct Arithmetic<'a, 'w> {
    kernels: Kernels,
    tw: &'a [Twiddles],
    residues: &'w mut [i32],
    tmp: &'w mut [i32],
}

impl Arithmetic<'_, '_> {
    fn prepare<'a>(&self, b: &[u32], storage: &'a mut [i32]) -> [&'a [i32]; 2] {
        let n = (2 * b.len()).max(8).next_power_of_two();
        assert_eq!(storage.len(), 2 * n);
        let tw = self.tw.first_chunk::<2>().expect("two transform primes");
        let (a, b_storage) = storage.split_at_mut(n);
        for ((f, p), tw) in [a, b_storage].into_iter().zip(PRIMES).zip(tw) {
            load(f, b);
            (self.kernels.forward)(f, p, tw.fw());
        }
        let (a, b) = storage.split_at(n);
        [a, b]
    }

    #[cfg(test)]
    fn multiply(&mut self, a: &[u32], b: &[u32], fb: Option<[&[i32]; 2]>) -> Vec<u32> {
        let mut out = vec![0; a.len() + b.len()];
        let len = self.multiply_add(a, b, &mut out, 0, fb);
        out.truncate(len);
        out
    }

    /// `a * b + out[..add_len]`, with the addend below `b`. The result is below `(a + 1) * b`
    /// and fits the same `a.len() + b.len()` digits as the product alone.
    fn multiply_add(
        &mut self,
        a: &[u32],
        b: &[u32],
        out: &mut [u32],
        add_len: usize,
        fb: Option<[&[i32]; 2]>,
    ) -> usize {
        if a.is_empty() || b.is_empty() {
            return add_len;
        }
        if b == [1] && add_len == 0 {
            out[..a.len()].copy_from_slice(a);
            return a.len();
        }
        let len = a.len() + b.len();
        let out = &mut out[..len];
        if let &[a0] = a {
            let a0 = a0 as u64;
            carry(out, |i| b.get(i).map_or(0, |&d| d as u64 * a0), add_len);
        } else if a.len().min(b.len()) < THRESHOLD {
            schoolbook_add(a, b, out, add_len);
        } else {
            let square = core::ptr::eq(a, b);
            self.ntt_add(a, b, square, out, add_len, fb);
        }
        out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1)
    }

    /// In-place [`Self::multiply_add`] with `a` stored at `out[hi_offset..hi_offset + hi_len]`
    /// and the addend stored in `out[..add_len]`.
    fn multiply_add_inplace(
        &mut self,
        out: &mut [u32],
        hi_offset: usize,
        hi_len: usize,
        b: &[u32],
        add_len: usize,
        fb: Option<[&[i32]; 2]>,
    ) -> usize {
        debug_assert!(add_len <= hi_offset);
        debug_assert!(hi_offset + hi_len <= out.len());
        if hi_len == 0 || b.is_empty() {
            return add_len;
        }
        if b == [1] && add_len == 0 {
            out.copy_within(hi_offset..hi_offset + hi_len, 0);
            return hi_len;
        }
        let len = hi_len + b.len();
        if hi_len == 1 {
            let a0 = out[hi_offset] as u64;
            let out = &mut out[..len];
            carry(out, |i| b.get(i).map_or(0, |&d| d as u64 * a0), add_len);
            return out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
        }
        if hi_len < THRESHOLD {
            let mut a = [0u32; THRESHOLD];
            a[..hi_len].copy_from_slice(&out[hi_offset..hi_offset + hi_len]);
            let out = &mut out[..len];
            schoolbook_add(&a[..hi_len], b, out, add_len);
            return out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
        }
        if b.len() < THRESHOLD {
            // `hi` and `out` can overlap when `out[..len]` extends past `hi_offset`, so
            // stage `hi` into `self.residues` (`i32` holds every base-58^3 digit) while
            // writing `out[..len]`. In `convert`, `hi < b` so `hi_len <= b.len() < THRESHOLD`
            // takes the stack path above; this handles general callers cleanly without
            // allocating.
            let out = if hi_len <= self.residues.len() {
                let a_buf = &mut self.residues[..hi_len];
                for (dst, &src) in a_buf.iter_mut().zip(&out[hi_offset..hi_offset + hi_len]) {
                    *dst = src as i32;
                }
                let out = &mut out[..len];
                schoolbook_add_short_b(a_buf, b, out, add_len);
                out
            } else {
                let a = out[hi_offset..hi_offset + hi_len].to_vec();
                let out = &mut out[..len];
                schoolbook_add(&a, b, out, add_len);
                out
            };
            return out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
        }
        // NTT path: both primes load `hi` into `residues` before `carry` writes `out`.
        let n = len.max(8).next_power_of_two();
        self.ntt_transform(&out[hi_offset..hi_offset + hi_len], b, false, n, fb);
        let out = &mut out[..len];
        self.ntt_finish(n, out, add_len);
        out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1)
    }

    fn ntt_add(
        &mut self,
        a: &[u32],
        b: &[u32],
        square: bool,
        out: &mut [u32],
        add_len: usize,
        fb: Option<[&[i32]; 2]>,
    ) {
        let n = out.len().max(8).next_power_of_two();
        self.ntt_transform(a, b, square, n, fb);
        self.ntt_finish(n, out, add_len);
    }

    fn ntt_transform(
        &mut self,
        a: &[u32],
        b: &[u32],
        square: bool,
        n: usize,
        fb: Option<[&[i32]; 2]>,
    ) {
        let r = &mut self.residues[..2 * n];
        let tmp = &mut self.tmp[..n];
        let tw = self.tw.first_chunk::<2>().expect("two transform primes");
        let (r1, r2) = r.split_at_mut(n);
        let spectra = fb.map_or([None; 2], |f| f.map(Some));
        for (((r, p), tw), f) in [r1, r2].into_iter().zip(PRIMES).zip(tw).zip(spectra) {
            if square && let Some(f) = f {
                r.copy_from_slice(&f[..n]);
            } else {
                load(r, a);
                (self.kernels.forward)(r, p, tw.fw());
            }
            if square {
                (self.kernels.square)(r, p);
            } else if let Some(f) = f {
                // The bit-reversed spectrum's first n entries are the smaller
                // cyclic transform. Here b.len() <= n, so no input folds.
                (self.kernels.pointwise)(r, &f[..n], p);
            } else {
                load(tmp, b);
                (self.kernels.forward)(tmp, p, tw.fw());
                (self.kernels.pointwise)(r, tmp, p);
            }
            (self.kernels.inverse)(r, p, tw.inverse(tmp));
        }
    }

    fn ntt_finish(&mut self, n: usize, out: &mut [u32], add_len: usize) {
        let len = out.len();
        let (r1, r2) = self.residues[..2 * n].split_at_mut(n);
        garner_two(
            &mut r1[..len.next_multiple_of(4)],
            &mut r2[..len.next_multiple_of(4)],
        );
        let q1 = PRIMES[0].q as u64;
        let (r1, r2) = (&r1[..len], &r2[..len]);
        carry(out, |i| r1[i] as u64 + q1 * r2[i] as u64, add_len);
    }
}

/// Schoolbook `a * b + out[..add_len]` with zero heap allocation when `min(a.len(), b.len()) < THRESHOLD`.
fn schoolbook_add(a: &[u32], b: &[u32], out: &mut [u32], add_len: usize) {
    debug_assert_eq!(out.len(), a.len() + b.len());
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    debug_assert!(short.len() < THRESHOLD);
    let len = out.len();
    if len <= 2 * THRESHOLD {
        let mut sums = [0u64; 2 * THRESHOLD];
        for (i, &s) in short.iter().enumerate() {
            for (acc, &l) in sums[i..].iter_mut().zip(long) {
                *acc += s as u64 * l as u64;
            }
        }
        let sums = &sums[..len];
        carry(out, |i| sums[i], add_len);
        return;
    }
    let mut c = 0u64;
    let mut tile = [0u64; SCHOOLBOOK_TILE];
    let mut base = 0;
    while base < len {
        let count = (len - base).min(SCHOOLBOOK_TILE);
        let buf = &mut tile[..count];
        buf.fill(0);
        let k_start = base.saturating_sub(long.len() - 1);
        let k_end = (base + count).min(short.len());
        for (k, &sk) in short[k_start..k_end].iter().enumerate() {
            let k = k + k_start;
            let j_start = base.saturating_sub(k);
            let j_end = (base + count - k).min(long.len());
            let dst_start = k + j_start - base;
            let sk = sk as u64;
            for (acc, &lj) in buf[dst_start..].iter_mut().zip(&long[j_start..j_end]) {
                *acc += sk * lj as u64;
            }
        }
        for (offset, &sum) in buf.iter().enumerate() {
            let i = base + offset;
            let add = if i < add_len { out[i] as u64 } else { 0 };
            let value = sum + c + add;
            out[i] = (value % BASE as u64) as u32;
            c = value / BASE as u64;
        }
        base += count;
    }
    debug_assert_eq!(c, 0);
}

/// Same as [`schoolbook_add`] for `a` staged in `i32` and `b.len() < THRESHOLD`.
fn schoolbook_add_short_b(a: &[i32], b: &[u32], out: &mut [u32], add_len: usize) {
    debug_assert_eq!(out.len(), a.len() + b.len());
    debug_assert!(b.len() < THRESHOLD);
    let len = out.len();
    let mut c = 0u64;
    let mut tile = [0u64; SCHOOLBOOK_TILE];
    let mut base = 0;
    while base < len {
        let count = (len - base).min(SCHOOLBOOK_TILE);
        let buf = &mut tile[..count];
        buf.fill(0);
        let k_start = base.saturating_sub(a.len() - 1);
        let k_end = (base + count).min(b.len());
        for (k, &bk) in b[k_start..k_end].iter().enumerate() {
            let k = k + k_start;
            let j_start = base.saturating_sub(k);
            let j_end = (base + count - k).min(a.len());
            let dst_start = k + j_start - base;
            let bk = bk as u64;
            for (acc, &aj) in buf[dst_start..].iter_mut().zip(&a[j_start..j_end]) {
                *acc += bk * aj as u64;
            }
        }
        for (offset, &sum) in buf.iter().enumerate() {
            let i = base + offset;
            let add = if i < add_len { out[i] as u64 } else { 0 };
            let value = sum + c + add;
            out[i] = (value % BASE as u64) as u32;
            c = value / BASE as u64;
        }
        base += count;
    }
    debug_assert_eq!(c, 0);
}

/// `r1` to `[0, q1)` and `r2` to `(r2 - r1) / q1 mod q2` in `[0, q2)`, from residues in
/// `(-q, q)`. The lengths are equal and a multiple of 4.
fn garner_two(r1: &mut [i32], r2: &mut [i32]) {
    core::cfg_select! {
        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon") => {
            super::neon::garner_two(r1, r2)
        }
        all(target_arch = "x86_64", target_feature = "sse2") => {
            if crate::cpu::avx512f() {
                // SAFETY: the CPU has AVX-512F.
                unsafe { super::avx512::garner_two(r1, r2) }
            } else if crate::cpu::avx2() {
                // SAFETY: the CPU has AVX2.
                unsafe { super::x86::garner_two_avx2(r1, r2) }
            } else {
                garner_two_portable(r1, r2)
            }
        }
        all(target_arch = "wasm32", target_feature = "simd128") => {
            super::wasm::garner_two(r1, r2)
        }
        _ => garner_two_portable(r1, r2),
    }
}

/// [`garner_two`] for any length.
#[cfg(any(
    test,
    not(any(
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        all(target_arch = "wasm32", target_feature = "simd128")
    ))
))]
#[inline(always)]
pub(super) fn garner_two_portable(r1: &mut [i32], r2: &mut [i32]) {
    use super::crt::GARNER;
    let [p1, p2, _] = PRIMES;
    assert_eq!(r1.len(), r2.len());
    for (r1, r2) in r1.iter_mut().zip(r2) {
        *r1 += (*r1 >> 31) & p1.q;
        // The difference is in (-q1-q2, q2), hence within i32. c12 is
        // balanced, so mont returns a value of magnitude below 0.75*q2.
        let v2 = p2.mont(*r2 - *r1, GARNER.c12, GARNER.c12q);
        *r2 = v2 + ((v2 >> 31) & p2.q);
    }
}

fn load(out: &mut [i32], digits: &[u32]) {
    let (head, tail) = out.split_at_mut(digits.len());
    for (to, &from) in head.iter_mut().zip(digits) {
        *to = from as i32; // BASE is below both primes.
    }
    tail.fill(0);
}

/// `out` = the coefficients `coef(i)` plus the first `add_len` digits of `out`, in base
/// `BASE`. The value must fit `out`.
///
/// One carry chain waits on a division per digit, so four chains run interleaved over
/// quarters of `out`, each starting without a carry. Each quarter's carry is then added
/// at the start of the next, which rarely changes more than three digits. Eight chains
/// measure no faster than four (M5).
fn carry(out: &mut [u32], coef: impl Fn(usize) -> u64, add_len: usize) {
    const K: usize = 4;
    let step = |digit: &mut u32, i: usize, carry: u64| {
        // Adding a digit raises the inductive carry bound to
        // MAX_COEFFICIENT / (BASE - 1) + 1; the complete sum still fits u64.
        let add = if i < add_len { *digit as u64 } else { 0 };
        let value = coef(i) + carry + add;
        *digit = (value % BASE as u64) as u32;
        value / BASE as u64
    };
    let s = out.len() / K;
    let mut carries = [0; K];
    let (quarters, _) = out.as_chunks_mut::<K>();
    let quarters = quarters.as_flattened_mut();
    let (ab, cd) = quarters.split_at_mut(quarters.len() / 2);
    let (a, b) = ab.split_at_mut(ab.len() / 2);
    let (c, d) = cd.split_at_mut(cd.len() / 2);
    for (j, (((a, b), c), d)) in a.iter_mut().zip(b).zip(c).zip(d).enumerate() {
        // Keep the four chains explicit: an inner reference iterator left them in memory.
        carries[0] = step(a, j, carries[0]);
        carries[1] = step(b, s + j, carries[1]);
        carries[2] = step(c, 2 * s + j, carries[2]);
        carries[3] = step(d, 3 * s + j, carries[3]);
    }
    for (i, digit) in (K * s..).zip(&mut out[K * s..]) {
        carries[K - 1] = step(digit, i, carries[K - 1]);
    }
    debug_assert_eq!(carries[K - 1], 0);
    for (k, &c) in carries[..K - 1].iter().enumerate() {
        let mut carry = c;
        for digit in &mut out[(k + 1) * s..] {
            if carry == 0 {
                break;
            }
            let value = *digit as u64 + carry;
            *digit = (value % BASE as u64) as u32;
            carry = value / BASE as u64;
        }
        debug_assert_eq!(carry, 0);
    }
}

/// Horner in groups of five bytes. A digit times 2^40 plus its carry is below 2^58.
fn leaf(bytes: &[u8]) -> Vec<u32> {
    let (_, bytes) = crate::encode::split_zeros(bytes);
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0; crate::encode::max_encoded_len(bytes.len()).div_ceil(3)];
    let len = leaf_into(bytes, &mut out);
    out.truncate(len);
    out
}

/// Converts a 64-byte big-endian block to trimmed base-58^3 digits using the fixed-64B
/// base-58^4 SIMD matrix kernel, then repacking every 3 base-58^4 columns (12 base-58
/// digits) into 4 base-58^3 digits.
fn leaf_64_into(x: &[u8; 64], out: &mut [u32]) -> usize {
    const B1: u32 = 58;
    const B2: u32 = 58 * 58;
    const B3: u32 = BASE;
    let c = crate::encode::matrix::fixed::columns_64(x);
    let mut d = [0u32; 30];
    for g in 0..7 {
        let c0 = c[3 * g];
        let c1 = c[3 * g + 1];
        let c2 = c[3 * g + 2];
        let q0 = c0 / B3;
        let r0 = c0 - q0 * B3;
        let q1 = c1 / B2;
        let r1 = c1 - q1 * B2;
        let q2 = c2 / B1;
        let r2 = c2 - q2 * B1;
        d[4 * g] = r0;
        d[4 * g + 1] = q0 + B1 * r1;
        d[4 * g + 2] = q1 + B2 * r2;
        d[4 * g + 3] = q2;
    }
    let c21 = c[21];
    let q21 = c21 / B3;
    d[28] = c21 - q21 * B3;
    d[29] = q21;
    let len = d.iter().rposition(|&v| v != 0).map_or(0, |i| i + 1);
    out[..len].copy_from_slice(&d[..len]);
    len
}

/// Converts big-endian `bytes` to trimmed base-58^3 digits in `out`.
fn leaf_into(bytes: &[u8], out: &mut [u32]) -> usize {
    let mut buf;
    let block = if let Ok(block) = <&[u8; 64]>::try_from(bytes) {
        block
    } else {
        let (_, bytes) = crate::encode::split_zeros(bytes);
        if bytes.is_empty() {
            return 0;
        }
        if bytes.len() <= 8 {
            let mut v = bytes.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64);
            let mut len = 0;
            while v != 0 {
                out[len] = (v % BASE as u64) as u32;
                len += 1;
                v /= BASE as u64;
            }
            return len;
        }
        if bytes.len() > 64 {
            return leaf_scalar_into(bytes, out);
        }
        buf = [0u8; 64];
        buf[64 - bytes.len()..].copy_from_slice(bytes);
        &buf
    };
    leaf_64_into(block, out)
}

/// Horner in groups of five bytes. A digit times 2^40 plus its carry is below 2^58.
fn leaf_scalar_into(bytes: &[u8], out: &mut [u32]) -> usize {
    let (_, bytes) = crate::encode::split_zeros(bytes);
    if bytes.is_empty() {
        return 0;
    }
    let mut len = 0;
    let mut feed = |value: u64, bits: u32| {
        let mut carry = value;
        for d in &mut out[..len] {
            let v = ((*d as u64) << bits) + carry;
            *d = (v % BASE as u64) as u32;
            carry = v / BASE as u64;
        }
        while carry != 0 {
            out[len] = (carry % BASE as u64) as u32;
            len += 1;
            carry /= BASE as u64;
        }
    };
    let (chunks, rem) = bytes.as_chunks::<5>();
    for chunk in chunks {
        let value = chunk.iter().fold(0u64, |c, &b| (c << 8) | b as u64);
        feed(value, 40);
    }
    if !rem.is_empty() {
        let value = rem.iter().fold(0u64, |c, &b| (c << 8) | b as u64);
        feed(value, 8 * rem.len() as u32);
    }
    len
}

fn inplace_capacity(leaf_cap: usize, powers: &[Power<'_, '_>]) -> usize {
    powers
        .iter()
        .fold(leaf_cap, |cap, p| (2 * cap).max(2 * p.digits.len()))
}

fn convert(
    x: &[u8],
    powers: &[Power<'_, '_>],
    leaf_cap: usize,
    arithmetic: &mut Arithmetic<'_, '_>,
    out: &mut [u32],
) -> usize {
    let Some((p, smaller)) = powers.split_last() else {
        return leaf_into(x, out);
    };
    if x.len() <= p.bytes {
        return convert(x, smaller, leaf_cap, arithmetic, out);
    }
    let (hi, lo) = x.split_at(x.len() - p.bytes);
    // Place `lo` in `out[..half]` and `hi` in `out[half..]` so both children share
    // `out` with no separate scratch buffer.
    let half = inplace_capacity(leaf_cap, smaller);
    let (lo_buf, hi_buf) = out.split_at_mut(half);
    let hi_len = convert(hi, smaller, leaf_cap, arithmetic, hi_buf);
    let lo_len = convert(lo, smaller, leaf_cap, arithmetic, lo_buf);
    arithmetic.multiply_add_inplace(out, half, hi_len, p.digits, lo_len, p.spectrum)
}

#[inline(always)]
fn three_digits(digit: u32) -> [u8; 3] {
    debug_assert!(digit < BASE);
    let [a, b] = crate::encode::matrix::CHAR_PAIRS[(digit / 58) as usize];
    [a, b, ALPHABET[(digit % 58) as usize]]
}

fn write(zeros: usize, digits: &[u32], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    let Some((&head, rest)) = digits.split_last() else {
        let out = output.get_mut(..zeros).ok_or(BufferTooSmall)?;
        if zeros != 0 {
            out.fill(b'1');
        }
        return Ok(zeros);
    };
    let head_chars = three_digits(head);
    let skip = head_chars.iter().take_while(|&&c| c == b'1').count();
    let head_len = 3 - skip;
    let len = zeros + head_len + 3 * rest.len();
    let out = output.get_mut(..len).ok_or(BufferTooSmall)?;
    let (prefix, body) = out.split_at_mut(zeros + head_len);
    if zeros != 0 {
        prefix[..zeros].fill(b'1');
    }
    prefix[zeros..].copy_from_slice(&head_chars[skip..]);
    for (dst, &digit) in body
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(rest.iter().rev())
    {
        *dst = three_digits(digit);
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use malachite_base::num::conversion::traits::{Digits, PowerOf2Digits};
    use malachite_nz::natural::Natural;
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    fn multiply_add(
        arithmetic: &mut Arithmetic<'_, '_>,
        a: &[u32],
        b: &[u32],
        add: &[u32],
        fb: Option<[&[i32]; 2]>,
    ) -> Vec<u32> {
        let mut out = vec![u32::MAX; a.len() + b.len()];
        out[..add.len()].copy_from_slice(add);
        let len = arithmetic.multiply_add(a, b, &mut out, add.len(), fb);
        out.truncate(len);
        out
    }

    fn oracle(input: &[u8]) -> Vec<u8> {
        let (zeros, x) = crate::encode::split_zeros(input);
        let n = Natural::from_power_of_2_digits_desc(8, x.iter().copied()).unwrap();
        let digits: Vec<u8> = n.to_digits_desc(&58);
        core::iter::repeat_n(b'1', zeros)
            .chain(digits.iter().map(|&d| ALPHABET[d as usize]))
            .collect()
    }

    fn check(input: &[u8], want: &[u8], kernels: Kernels, buffers: bool) {
        let (zeros, x) = crate::encode::split_zeros(input);
        let mut out = vec![0xa5; want.len() + 32];
        let n = encode_with(zeros, x, &mut out[8..], kernels)
            .unwrap()
            .unwrap();
        assert_eq!(n, want.len());
        assert_eq!(&out[8..8 + n], want);
        assert!(out[..8].iter().chain(&out[8 + n..]).all(|&c| c == 0xa5));
        if buffers {
            let mut exact = vec![0xa5; want.len()];
            assert_eq!(
                encode_with(zeros, x, &mut exact, kernels),
                Some(Ok(want.len()))
            );
            assert_eq!(exact, want);
            if !want.is_empty() {
                assert_eq!(
                    encode_with(zeros, x, &mut exact[..want.len() - 1], kernels),
                    Some(Err(BufferTooSmall))
                );
            }
        }
    }

    #[test]
    fn sizes_and_coefficient_bound() {
        assert_eq!(try_encode(0, &[], &mut []), None);
        assert_eq!(encode_with(0, &[], &mut [], Kernels::best()), Some(Ok(0)));
        assert!(layout(usize::MAX).is_none());
        assert!(layout((1 << MAX_LOG) * 2 + 1).is_none());
        for bytes in [0, 1, 31, 32, 33, 4096, 1 << 20, 1 << 24] {
            if let Some((unit, levels, points)) = layout(bytes) {
                assert!(unit <= LEAF_BYTES);
                assert!(points.is_power_of_two() && points <= 1 << MAX_LOG);
                assert!(levels == 0 || unit << levels >= bytes);
            }
        }
        assert!(MAX_COEFFICIENT < PRIMES[0].q as u64 * PRIMES[1].q as u64);
    }

    #[test]
    fn quarter_carries_match_serial_with_addends_and_tails() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5817);
        for len in 0usize..=65 {
            for pattern in 0..3 {
                let coefficients: Vec<u64> = (0..len)
                    .map(|i| {
                        if len <= 4 {
                            u64::from(BASE / 2 - 1)
                        } else if i >= len.saturating_sub(4) {
                            0
                        } else if pattern == 0 {
                            MAX_COEFFICIENT
                        } else {
                            rng.next_u64() % (MAX_COEFFICIENT + 1)
                        }
                    })
                    .collect();
                let digits: Vec<u32> = (0..len)
                    .map(|i| {
                        if len <= 4 {
                            BASE / 2 - 1
                        } else if i >= len.saturating_sub(4) {
                            0
                        } else if pattern == 2 {
                            rng.next_u32() % BASE
                        } else {
                            BASE - 1
                        }
                    })
                    .collect();
                for add_len in 0..=len {
                    let mut expected = Vec::with_capacity(len);
                    let mut c = 0;
                    for i in 0..len {
                        let value = coefficients[i]
                            + c
                            + if i < add_len { u64::from(digits[i]) } else { 0 };
                        expected.push((value % u64::from(BASE)) as u32);
                        c = value / u64::from(BASE);
                    }
                    assert_eq!(c, 0);
                    let mut guarded = vec![0xa5a5_a5a5; len + 2];
                    guarded[1..1 + len].copy_from_slice(&digits);
                    carry(&mut guarded[1..1 + len], |i| coefficients[i], add_len);
                    assert_eq!(&guarded[1..1 + len], expected, "len {len}, add {add_len}");
                    assert_eq!((guarded[0], guarded[len + 1]), (0xa5a5_a5a5, 0xa5a5_a5a5));
                }
            }
        }
    }

    #[test]
    fn quarter_carries_reach_nonzero_tails_and_cross_quarters() {
        for len in 5..=7 {
            let mut coefficients = vec![1; len];
            coefficients[..3].fill(0);
            coefficients[3] = u64::from(BASE);
            let mut digits = vec![1; len];
            digits[..4].fill(0);
            carry(&mut digits, |i| coefficients[i], len);
            assert_eq!(&digits[..4], &[0; 4]);
            assert_eq!(digits[4], 3);
            assert!(digits[5..].iter().all(|&d| d == 2));
        }
        let mut coefficients = [u64::from(BASE - 1); 17];
        coefficients[..3].fill(0);
        coefficients[3] = u64::from(BASE);
        coefficients[16] = 0;
        let mut digits = [0; 17];
        carry(&mut digits, |i| coefficients[i], 0);
        assert_eq!(&digits[..16], &[0; 16]);
        assert_eq!(digits[16], 1);
    }

    #[test]
    fn selection_preserves_fallback_and_short_buffers() {
        // Sizes and the sixteenths of their root transform used, rounded down: the first
        // and last sizes of each rule and of the Wasm and native minimums.
        for (bytes, used) in [
            (768, 10),
            (769, 10),
            (1152, 8),
            (2304, 8),
            (3072, 10),
            (3073, 10),
            (4096, 14),
            (4097, 14),
            (4480, 15),
            (4481, 7),
            (5120, 9),
            (6144, 10),
            (8192, 14),
            (8960, 15),
            (8961, 7),
            (10_240, 9),
            (12_288, 10),
            (17_920, 15),
            (17_921, 7),
            (27_648, 12),
            (27_649, 12),
            (32_768, 14),
            (65_536, 14),
            (71_680, 15),
            (71_681, 7),
            (89_976, 9),
            (89_977, 10),
            (98_304, 10),
            (107_972, 11),
            (107_973, 12),
            (262_143, 14),
            (573_440, 15),
            (573_441, 7),
            (786_432, 10),
            (1_048_575, 14),
            (1_048_576, 14),
        ] {
            let (_, _, points) = layout(bytes).unwrap();
            let digits = crate::encode::max_encoded_len(bytes).div_ceil(3);
            assert_eq!(digits * 16 / points, used, "{bytes} bytes");
            let (minimum, utilization) = dispatch::thresholds();
            let selected = dispatch::supported() && bytes > minimum && used >= utilization;
            assert_eq!(
                try_encode(0, &vec![255; bytes], &mut []),
                selected.then_some(Err(BufferTooSmall)),
                "{bytes} bytes"
            );
        }
    }

    #[test]
    fn avx2_policy_avoids_padding_and_small_inputs() {
        assert_eq!(
            dispatch::x86_thresholds(true),
            (MIN_BYTES, dispatch::MIN_USED)
        );
        assert_eq!(dispatch::x86_thresholds(false), (16 << 10, 14));
        let (min_bytes, min_used) = dispatch::x86_thresholds(false);
        let policy = |bytes| dispatch::preferred_with(bytes, min_bytes, min_used);
        assert!(!policy(16 << 10));
        assert!(policy(32 << 10));
        assert!(!policy(17_921));
        assert!(!policy(35_841));
        assert!(!policy(24 << 10));
        assert!(!policy(31_490));
        assert!(policy(31_491));
        assert!(policy(64 << 10));
        assert!(!policy(usize::MAX));
    }

    #[test]
    fn leaf_64_matches_scalar() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5806_0064);
        let check_leaf = |data: &[u8]| {
            let cap = crate::encode::max_encoded_len(data.len()).div_ceil(3);
            let mut got = vec![0xA5A5_A5A5; cap + 2];
            let mut want = vec![0xA5A5_A5A5; cap + 2];
            let gl = leaf_into(data, &mut got[1..1 + cap]);
            let wl = leaf_scalar_into(data, &mut want[1..1 + cap]);
            assert_eq!(gl, wl, "len {}", data.len());
            assert_eq!(&got[1..1 + gl], &want[1..1 + wl], "len {}", data.len());
            assert_eq!(got[0], 0xA5A5_A5A5);
            assert_eq!(got[1 + cap], 0xA5A5_A5A5);
        };
        for len in 0..=65 {
            let mut random = vec![0u8; len];
            rng.fill_bytes(&mut random);
            check_leaf(&random);
            check_leaf(&vec![0xFF; len]);
            check_leaf(&vec![0x00; len]);
            if len > 0 {
                let mut high = vec![0u8; len];
                high[0] = 1;
                check_leaf(&high);
                let mut low = vec![0u8; len];
                low[len - 1] = 1;
                check_leaf(&low);
                let mut leading_zero = random.clone();
                leading_zero[0] = 0;
                check_leaf(&leading_zero);
            }
        }
        // Carry-split fallback inputs for 64 bytes.
        for block in crate::encode::matrix::fixed::split_fallbacks(&mut rng, 4, 20) {
            check_leaf(&block);
        }
    }

    #[test]
    fn selected_radix_matches_division_tree() {
        if !dispatch::supported() || !dispatch::preferred(32 << 10) {
            return;
        }
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5802);
        let mut input = vec![0u8; 32 << 10];
        rng.fill_bytes(&mut input);
        input[0] |= 1;
        let mut want = vec![0; crate::encode::max_encoded_len(input.len())];
        let n = super::super::internals::owned::encode_ntt(&input, &mut want).unwrap();
        let mut actual = vec![0; want.len()];
        assert_eq!(try_encode(0, &input, &mut actual), Some(Ok(n)));
        assert_eq!(&actual[..n], &want[..n]);
    }

    #[test]
    fn products_match_natural() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5803);
        for kernels in [Kernels::best(), Kernels::portable()] {
            let tables = Tables::new(11);
            let mut work = vec![0; 3 << 11];
            let (residues, tmp) = work.split_at_mut(2 << 11);
            let mut arithmetic = Arithmetic {
                kernels,
                tw: &tables.tw,
                residues,
                tmp,
            };
            for (n, m) in [1, 63, 64, 65, 127, 128, 129, 255, 256, 257, 511]
                .map(|n| (n, n + 1))
                .into_iter()
                .chain([(64, 129), (96, 257)])
            {
                for maximum in [false, true] {
                    let a: Vec<u32> = (0..n)
                        .map(|_| {
                            if maximum {
                                BASE - 1
                            } else {
                                rng.next_u32() % BASE
                            }
                        })
                        .collect();
                    let b: Vec<u32> = (0..m)
                        .map(|_| {
                            if maximum {
                                BASE - 1
                            } else {
                                (rng.next_u32() % BASE) | 1
                            }
                        })
                        .collect();
                    let value =
                        |d: &[u32]| Natural::from_digits_asc(&BASE, d.iter().copied()).unwrap();
                    let want: Vec<u32> = (&value(&a) * &value(&b)).to_digits_asc(&BASE);
                    assert_eq!(arithmetic.multiply(&a, &b, None), want, "length {n}");
                    let mut spectrum = vec![0; 2 * (2 * b.len()).max(8).next_power_of_two()];
                    let fb = arithmetic.prepare(&b, &mut spectrum);
                    assert_eq!(
                        arithmetic.multiply(&a, &b, Some(fb)),
                        want,
                        "prepared length {n}"
                    );
                    let square: Vec<u32> = (&value(&b) * &value(&b)).to_digits_asc(&BASE);
                    assert_eq!(
                        arithmetic.multiply(&b, &b, Some(fb)),
                        square,
                        "square length {n}"
                    );
                    let add: Vec<u32> = (value(&b) - Natural::from(1u8)).to_digits_asc(&BASE);
                    let sum: Vec<u32> =
                        (&value(&a) * &value(&b) + value(&add)).to_digits_asc(&BASE);
                    assert_eq!(multiply_add(&mut arithmetic, &a, &b, &add, Some(fb)), sum);
                    let one_sum: Vec<u32> = (value(&b) + value(&add)).to_digits_asc(&BASE);
                    assert_eq!(
                        multiply_add(&mut arithmetic, &[1], &b, &add, Some(fb)),
                        one_sum
                    );
                    let max_digit = [BASE - 1];
                    let single_sum: Vec<u32> =
                        (&value(&max_digit) * &value(&b) + value(&add)).to_digits_asc(&BASE);
                    assert_eq!(
                        multiply_add(&mut arithmetic, &max_digit, &b, &add, Some(fb)),
                        single_sum
                    );
                    assert_eq!(multiply_add(&mut arithmetic, &[], &b, &add, Some(fb)), add);
                }
            }
        }
    }

    #[test]
    fn sparse_unbalanced_schoolbook_and_inplace_match_natural() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5806);
        let tables = Tables::new(11);
        let mut work = vec![0; 3 << 11];
        let (residues, tmp) = work.split_at_mut(2 << 11);
        let mut arithmetic = Arithmetic {
            kernels: Kernels::best(),
            tw: &tables.tw,
            residues,
            tmp,
        };
        let value = |d: &[u32]| Natural::from_digits_asc(&BASE, d.iter().copied()).unwrap();
        for b_len in [1, 16, 31, 32, 64, 65, 128, 257, 600] {
            for a_len in [0, 1, 2, 3, 15, 31, 32, 48] {
                if a_len >= THRESHOLD && b_len >= THRESHOLD && a_len + b_len > 1 << 11 {
                    continue;
                }
                for maximum in [false, true] {
                    let a: Vec<u32> = (0..a_len)
                        .map(|_| {
                            if maximum {
                                BASE - 1
                            } else {
                                rng.next_u32() % BASE
                            }
                        })
                        .collect();
                    let b: Vec<u32> = (0..b_len)
                        .map(|_| {
                            if maximum {
                                BASE - 1
                            } else {
                                (rng.next_u32() % BASE) | 1
                            }
                        })
                        .collect();
                    let add: Vec<u32> = if b.is_empty() || (b.len() == 1 && b[0] <= 1) {
                        Vec::new()
                    } else {
                        (value(&b) - Natural::from(1u8)).to_digits_asc(&BASE)
                    };
                    let want: Vec<u32> =
                        (&value(&a) * &value(&b) + value(&add)).to_digits_asc(&BASE);
                    assert_eq!(
                        multiply_add(&mut arithmetic, &a, &b, &add, None),
                        want,
                        "separate a={a_len} b={b_len} max={maximum}"
                    );
                    // Test in-place with `hi` placed immediately after `lo` (tightest overlap)
                    // and with a larger `half`.
                    for extra_half in [0, 7] {
                        let half = add.len().max(a_len) + extra_half;
                        let total = (half + a_len).max(a_len + b_len) + 4;
                        let mut buf = vec![0xa5a5_a5a5; total];
                        buf[..add.len()].copy_from_slice(&add);
                        buf[half..half + a_len].copy_from_slice(&a);
                        let len = arithmetic.multiply_add_inplace(
                            &mut buf,
                            half,
                            a_len,
                            &b,
                            add.len(),
                            None,
                        );
                        assert_eq!(
                            &buf[..len],
                            want,
                            "inplace a={a_len} b={b_len} half={half} max={maximum}"
                        );
                    }
                    // Test b == [1] && add_len == 0 in-place copy_within path.
                    if a_len > 0 {
                        let half = a_len + 3;
                        let mut buf = vec![0xa5a5_a5a5; half + a_len + 2];
                        buf[half..half + a_len].copy_from_slice(&a);
                        let len =
                            arithmetic.multiply_add_inplace(&mut buf, half, a_len, &[1], 0, None);
                        assert_eq!(&buf[..len], &a[..], "inplace unit b a={a_len}");
                    }
                }
            }
        }
    }

    #[test]
    fn inplace_digit_capacity_and_edge_patterns() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5807);
        // Small, power-of-two, non-power-of-two, and boundary lengths across tree depths.
        let lengths = [
            1, 32, 33, 63, 64, 65, 96, 127, 128, 129, 192, 255, 256, 257, 384, 511, 512, 513, 768,
            1023, 1024, 1025, 1536, 2048, 3072, 3073, 4095, 4096, 4097, 6144, 8192, 12_288, 16_384,
            32_768, 32_769,
        ];
        for len in lengths {
            // Verify recursive capacity invariant against actual power lengths.
            let (unit, levels, _) = layout(len).unwrap();
            if levels > 0 {
                let power_capacity = |bytes| crate::encode::max_encoded_len(bytes).div_ceil(3);
                let leaf_cap = power_capacity(unit);
                let mut cap = leaf_cap;
                for i in 0..levels {
                    let p_cap = power_capacity(unit << i);
                    assert!(
                        cap >= p_cap,
                        "len {len} level {i}: child cap {cap} < power cap {p_cap}"
                    );
                    cap = (2 * cap).max(2 * p_cap);
                }
            }
            // All-0xFF (maximum digits), sparse (top byte set + single low bit, triggering
            // unbalanced schoolbook at upper levels), alternating, and random.
            let all_ff = vec![0xff; len];
            let mut sparse = vec![0u8; len];
            sparse[0] = 1;
            if len > 1 {
                sparse[len - 1] = 1;
            }
            let mut top_only = vec![0u8; len];
            top_only[0] = 0x80;
            let mut random = vec![0u8; len];
            rng.fill_bytes(&mut random);
            random[0] |= 1;
            for data in [all_ff, sparse, top_only, random] {
                let want = oracle(&data);
                check(&data, &want, Kernels::best(), len <= 4097);
            }
        }
    }

    #[test]
    fn small_inputs_match_bs58() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5804);
        for len in (0..100).chain([
            127, 128, 129, 255, 256, 257, 511, 512, 513, 1023, 1024, 2049, 4096, 8193,
        ]) {
            let mut random = vec![0; len];
            rng.fill_bytes(&mut random);
            let mut sparse = vec![0; len];
            if len != 0 {
                sparse[0] = 1;
                sparse[len - 1] = 1;
            }
            for data in [random, sparse, vec![255; len], vec![0; len]] {
                let want = bs58::encode(&data).into_vec();
                check(&data, &want, Kernels::best(), true);
            }
        }
    }

    #[test]
    fn large_inputs_match_malachite() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5805);
        for len in [
            16_383, 16_384, 16_385, 32_767, 32_768, 32_769, 65_535, 65_536, 65_537, 262_144,
            1_048_576,
        ] {
            let mut data = vec![0; len + 7];
            rng.fill_bytes(&mut data[7..]);
            data[7] |= 1;
            let want = oracle(&data);
            check(&data, &want, Kernels::best(), len <= 65_537);
            if len <= 65_537 {
                check(&data, &want, Kernels::portable(), true);
            }
        }
        for pattern in 0..3 {
            let mut data = vec![255; 1_048_576];
            if pattern == 1 {
                data.fill(0);
                data[0] = 1;
                data[1_048_575] = 1;
            } else if pattern == 2 {
                data[100_000..400_000].fill(0);
                data[600_000..900_000].fill(1);
            }
            check(&data, &oracle(&data), Kernels::best(), false);
        }
    }
}
