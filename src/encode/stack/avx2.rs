//! Rolling products and two local carry steps for the AVX2 stack encoder.

use super::{BASE, CHUNK_DIGITS, KARATSUBA_THRESHOLD};
use core::arch::x86_64::*;

const SCALE: u64 = 1 << 55;
const MAX_COEF: u64 = CHUNK_DIGITS as u64 * (BASE - 1).pow(2) + BASE - 1;
const MAX_CARRY: u64 = CHUNK_DIGITS as u64 * BASE;

/// Rolling AVX2 convolution over 7 or 12 YMM accumulators. Four rows
/// finalize four coefficients. Each 32-by-32 product is exact in u64.
#[target_feature(enable = "avx2")]
pub(super) fn product(out: &mut [u64], a: &[u32], b: &[u32]) {
    if b.len() <= 22 {
        rolling::<7>(out, a, b);
    } else {
        rolling::<12>(out, a, b);
    }
}

#[target_feature(enable = "avx2")]
fn rolling<const W: usize>(out: &mut [u64], a: &[u32], b: &[u32]) {
    const {
        assert!(W == 7 || W == 12);
        assert!(KARATSUBA_THRESHOLD == 44);
    }
    assert!(b.len() <= 4 * W - 3 && out.len() == a.len() + b.len());
    // Widen b once so each vpmuludq can read four adjacent values directly.
    let mut padded = [0u64; 52];
    for (dst, &v) in padded[4..].iter_mut().zip(b) {
        *dst = u64::from(v);
    }
    let zero = _mm256_setzero_si256();
    let mut sums = [zero; W];
    let (full, rem) = out.split_at_mut(a.len() / 4 * 4);
    // Row r of group g adds a[4*g+r] * b[4*u+s-r] to lane s of vector
    // u, which holds coefficient 4*(g+u)+s. Once all four rows in a group
    // have contributed, no future product can affect its first vector.
    for (g, group) in a.chunks(4).enumerate() {
        for (r, &v) in group.iter().enumerate() {
            let av = _mm256_set1_epi32(v as i32);
            for (u, sum) in sums.iter_mut().enumerate() {
                let offset = 4 + 4 * u - r;
                // SAFETY: u <= 11, r <= 3. The start is in 1..=48,
                // so all four u64 lanes are within the initialized array.
                let bv = unsafe { _mm256_loadu_si256(padded.as_ptr().add(offset).cast()) };
                *sum = _mm256_add_epi64(*sum, _mm256_mul_epu32(av, bv));
            }
        }
        if group.len() == 4 {
            let dst = &mut full[4 * g..4 * g + 4];
            // SAFETY: dst holds exactly four u64 values.
            unsafe { _mm256_storeu_si256(dst.as_mut_ptr().cast(), sums[0]) };
            // Rebuild the window to keep the accumulators in registers.
            // Shifting the array in place caused spills with LLVM 23.
            sums = core::array::from_fn(|i| if i + 1 < W { sums[i + 1] } else { zero });
        }
    }
    // At most b.len() + 3 coefficients remain, including the carry slot.
    // The final incomplete group did not advance the window.
    for (i, sum) in sums.into_iter().enumerate() {
        if rem.len() >= (i + 1) * 4 {
            // SAFETY: the whole vector fits by the preceding check.
            unsafe { _mm256_storeu_si256(rem.as_mut_ptr().add(i * 4).cast(), sum) };
        } else if rem.len() > i * 4 {
            let lanes = (rem.len() - i * 4) as i64;
            let mask =
                _mm256_cmpgt_epi64(_mm256_set1_epi64x(lanes), _mm256_setr_epi64x(0, 1, 2, 3));
            // SAFETY: i*4 is inside rem and only its final 1..=3
            // elements are enabled by the mask.
            unsafe { _mm256_maskstore_epi64(rem.as_mut_ptr().add(i * 4).cast(), mask, sum) };
        }
    }
}

/// Return `[prev[3], curr[0], curr[1], curr[2]]`.
#[target_feature(enable = "avx2")]
#[inline]
fn shift(prev: __m256i, curr: __m256i) -> __m256i {
    let halves = _mm256_permute2x128_si256::<0x21>(prev, curr);
    _mm256_alignr_epi8::<8>(curr, halves)
}

/// For `B = 58^4` each coefficient is at most `MAX_COEF`, and any added digit
/// is below B. The caller passes `add_len <= out.len() <= 2*CHUNK_DIGITS`.
/// Move two successive carry estimates to the next column. Check for
/// overflows after the second step, repairing the complete prefix if needed.
#[target_feature(enable = "avx2")]
pub(super) fn carry(out: &mut [u32], coef: &[u64], add_len: usize, carry_in: u64) -> u64 {
    const {
        assert!(MAX_COEF < SCALE && BASE > 1 << 23);
        assert!((MAX_COEF + BASE - 1 + MAX_CARRY) / BASE <= MAX_CARRY);
        assert!(SCALE.div_ceil(BASE) < 1 << 32);
        assert!(MAX_CARRY + 4 * BASE < 1 << 31 && (MAX_CARRY + 4 * BASE) * BASE < SCALE);
    }
    debug_assert!(add_len <= out.len() && out.len() <= 2 * CHUNK_DIGITS);
    debug_assert!(carry_in <= MAX_CARRY && coef.iter().all(|&c| c <= MAX_COEF));
    assert_eq!(out.len(), coef.len());
    let zero = _mm256_setzero_si256();
    let base = _mm256_set1_epi64x(BASE as i64);
    let lower = _mm256_set1_epi64x((SCALE / BASE) as i64);
    let upper = _mm256_set1_epi64x(SCALE.div_ceil(BASE) as i64);
    let mut first = _mm256_set1_epi64x(carry_in as i64);
    let mut second = zero;
    let mut max = zero;
    let (blocks, tail) = out.as_chunks_mut::<4>();
    let n = blocks.len() * 4;
    for (k, (dst, src)) in blocks.iter_mut().zip(coef.as_chunks::<4>().0).enumerate() {
        // SAFETY: src contains four u64 coefficients.
        let c = unsafe { _mm256_loadu_si256(src.as_ptr().cast()) };
        // Divide by B with a 32-bit multiply. Truncating c loses less than
        // 2^23/B < 1, and rounding the reciprocal down loses at most
        // c/2^55 < 1 more. Thus q is at most two short, leaving r < 3B.
        let q = _mm256_srli_epi64::<32>(_mm256_mul_epu32(_mm256_srli_epi64::<23>(c), lower));
        let r = _mm256_sub_epi64(c, _mm256_mul_epu32(q, base));
        let mut v = _mm256_add_epi64(r, shift(first, q));
        first = q;
        if 4 * k < add_len {
            // SAFETY: dst contains four initialized u32 values.
            let add = unsafe { _mm_loadu_si128(dst.as_ptr().cast()) };
            let mask = _mm_cmpgt_epi32(
                _mm_set1_epi32((add_len - 4 * k) as i32),
                _mm_setr_epi32(0, 1, 2, 3),
            );
            v = _mm256_add_epi64(v, _mm256_cvtepu32_epi64(_mm_and_si128(add, mask)));
        }
        // v < 3B + 175B + B = 179B fits in 31 bits. The upward
        // reciprocal gives the exact quotient since v/2^55 < 1/B.
        let p = _mm256_srli_epi64::<55>(_mm256_mul_epu32(v, upper));
        let d = _mm256_sub_epi64(v, _mm256_mul_epu32(p, base));
        let z = _mm256_add_epi64(d, shift(second, p));
        second = p;
        max = _mm256_max_epu32(max, z);
        // Each z is below B+179. Pack the low halves of four u64 lanes.
        let packed = _mm256_permutevar8x32_epi32(z, _mm256_setr_epi32(0, 2, 4, 6, 0, 0, 0, 0));
        // SAFETY: dst contains four u32 slots.
        unsafe { _mm_storeu_si128(dst.as_mut_ptr().cast(), _mm256_castsi256_si128(packed)) };
    }
    // Only the final q and p have yet to be shifted. z < B+179 means
    // any outstanding correction is a single unit, even along a chain.
    let mut carry = _mm256_extract_epi64::<3>(_mm256_add_epi64(first, second)) as u64;
    let overflow = _mm256_cmpgt_epi32(max, _mm256_set1_epi32(BASE as i32 - 1));
    if _mm256_movemask_epi8(overflow) != 0 {
        carry += super::normalize_extra(blocks.as_flattened_mut());
    }
    super::carry_serial(tail, &coef[n..], add_len.saturating_sub(n), carry)
}
