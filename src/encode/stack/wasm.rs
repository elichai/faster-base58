//! Two local carry estimates for the Wasm SIMD128 stack encoder.

use super::{BASE, CHUNK_DIGITS};
use core::arch::wasm32::*;

const SCALE: u64 = 1 << 55;
const MAX_COEF: u64 = CHUNK_DIGITS as u64 * (BASE - 1).pow(2) + BASE - 1;
const MAX_CARRY: u64 = CHUNK_DIGITS as u64 * BASE;

#[inline(always)]
fn high(a: v128, b: v128) -> v128 {
    i32x4_shuffle::<1, 3, 5, 7>(u64x2_extmul_low_u32x4(a, b), u64x2_extmul_high_u32x4(a, b))
}

/// Handle four columns together. Each coefficient has at most `CHUNK_DIGITS`
/// products of normalized digits and one low digit.
pub(super) fn carry(out: &mut [u32], coef: &[u64], add_len: usize, carry_in: u64) -> u64 {
    const {
        assert!(MAX_COEF < SCALE && BASE > 1 << 23);
        assert!((MAX_COEF + MAX_CARRY).div_ceil(BASE) <= MAX_CARRY);
        assert!(SCALE.div_ceil(BASE) < 1 << 32);
        assert!(MAX_CARRY + 4 * BASE < 1 << 31 && (MAX_CARRY + 4 * BASE) * BASE < SCALE);
    }
    debug_assert!(carry_in <= MAX_CARRY && coef.iter().all(|&c| c <= MAX_COEF));
    assert_eq!(out.len(), coef.len());
    // As in matrix/wasm.rs, obscure the multipliers to keep the
    // widening products as extmul instead of general i64x2 multiplies.
    let lower = *core::hint::black_box(&u32x4_splat((SCALE / BASE) as u32));
    let upper = *core::hint::black_box(&u32x4_splat(SCALE.div_ceil(BASE) as u32));
    let mut first = u32x4_splat(carry_in as u32);
    let mut second = u32x4_splat(0);
    let mut max = second;
    let (blocks, tail) = out.as_chunks_mut::<4>();
    let n = blocks.len() * 4;
    for (k, (dst, src)) in blocks.iter_mut().zip(coef.as_chunks::<4>().0).enumerate() {
        // SAFETY: src has four consecutive u64s, loaded in two halves.
        let (a, b) = unsafe {
            (
                v128_load(src.as_ptr().cast()),
                v128_load(src.as_ptr().add(2).cast()),
            )
        };
        let lo = i32x4_shuffle::<0, 2, 4, 6>(a, b);
        let hi = i32x4_shuffle::<0, 2, 4, 6>(u64x2_shr(a, 23), u64x2_shr(b, 23));
        // Dropping 23 bits loses < 2^23/BASE units and rounding the
        // reciprocal down loses < c/2^55 more. The residual is below
        // 3*BASE, so subtracting in the low 32 bits gives it exactly.
        let q = high(hi, lower);
        let r = i32x4_sub(lo, i32x4_mul(q, u32x4_splat(BASE as u32)));
        let mut v = i32x4_add(r, i32x4_shuffle::<3, 4, 5, 6>(first, q));
        first = q;
        if 4 * k < add_len {
            let mask = u32x4_lt(u32x4(0, 1, 2, 3), u32x4_splat((add_len - 4 * k) as u32));
            // SAFETY: dst contains four initialized u32s.
            let add = unsafe { v128_load(dst.as_ptr().cast()) };
            v = i32x4_add(v, v128_and(mask, add));
        }
        // v < 179*BASE, so v*BASE < 2^55. Rounding the reciprocal
        // up now gives the exact quotient.
        let p = u32x4_shr(high(v, upper), 23);
        let z = i32x4_add(
            i32x4_sub(v, i32x4_mul(p, u32x4_splat(BASE as u32))),
            i32x4_shuffle::<3, 4, 5, 6>(second, p),
        );
        second = p;
        max = u32x4_max(z, max);
        // SAFETY: dst holds four u32s.
        unsafe { v128_store(dst.as_mut_ptr().cast(), z) };
    }
    let mut carry = u64::from(u32x4_extract_lane::<3>(i32x4_add(first, second)));
    if v128_any_true(u32x4_ge(max, u32x4_splat(BASE as u32))) {
        carry += super::normalize_extra(blocks.as_flattened_mut());
    }
    super::carry_serial(tail, &coef[n..], add_len.saturating_sub(n), carry)
}
