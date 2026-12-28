//! AVX-512F and IFMA operations on base-58^4 columns of the stack encoder.

use super::{BASE, CHUNK_DIGITS, KARATSUBA_THRESHOLD};
use crate::common::ALPHABET;
use core::arch::x86_64::*;

const SCALE: u64 = 1 << 52;

// Generate both windows with their exact target features so the multiply-add
// stays inside the loop on CPUs with and without IFMA. Each operand fits in
// 32 bits. Even after two Karatsuba sums each product fits in 52 bits, so
// IFMA and widening multiplication add the same value to a full u64 lane.
macro_rules! define_product {
    ($name:ident, $features:literal, $madd:ident) => {
        #[target_feature(enable = $features)]
        pub(super) fn $name<const W: usize>(out: &mut [u64], a: &[u32], b: &[u32]) {
            const {
                assert!(W == 4 || W == 7);
                assert!(KARATSUBA_THRESHOLD == 44 && CHUNK_DIGITS <= 4 * KARATSUBA_THRESHOLD);
                assert!((4 * (BASE - 1)).pow(2) < SCALE);
            }
            let bound = if W == 4 { 22 } else { 44 };
            assert!(a.len() <= bound && b.len() <= bound && out.len() == a.len() + b.len());
            let mut padded = [0u64; 64];
            for (dst, &v) in padded[8..].iter_mut().zip(b) {
                *dst = u64::from(v);
            }
            let bp = padded.as_ptr();
            let zero = _mm512_setzero_si512();
            let mut sums = [zero; W];
            let (full, rem) = out.split_at_mut(a.len() / 8 * 8);

            // Keep the last partial group in the same loop. A separate fixed-width
            // loop hoisted dozens of overlapping loads, spilling vectors on x86-64.
            // Row r of group g adds a[8*g+r] * b[8*u+s-r] to lane s of vector u,
            // which holds coefficient 8*(g+u)+s. W covers bound+7 padded lanes.
            for (g, group) in a.chunks(8).enumerate() {
                for (r, &v) in group.iter().enumerate() {
                    let av = _mm512_set1_epi64(i64::from(v));
                    for (u, sum) in sums.iter_mut().enumerate() {
                        if 8 * u < bound + r {
                            let offset = 8 + 8 * u - r;
                            // SAFETY: u <= 6, r <= 7. The start is in 1..=56, so
                            // all eight u64 lanes lie within the initialized array.
                            let bv = unsafe { _mm512_loadu_epi64(bp.add(offset).cast()) };
                            *sum = $madd(*sum, av, bv);
                        }
                    }
                }
                if group.len() == 8 {
                    // Later rows cannot change the first eight coefficients.
                    let dst = &mut full[8 * g..8 * g + 8];
                    // SAFETY: dst holds eight u64 values.
                    unsafe { _mm512_storeu_epi64(dst.as_mut_ptr().cast(), sums[0]) };
                    // Rebuild the window so LLVM can keep accumulators in registers.
                    sums = core::array::from_fn(|i| if i + 1 < W { sums[i + 1] } else { zero });
                }
            }
            // rem has b.len() + a.len()%8 <= bound+7 coefficients, including
            // the zero slot for the top carry.
            let (windows, last) = rem.as_chunks_mut::<8>();
            for (dst, &v) in windows.iter_mut().zip(&sums) {
                // SAFETY: dst holds eight u64 values.
                unsafe { _mm512_storeu_epi64(dst.as_mut_ptr().cast(), v) };
            }
            if !last.is_empty() {
                let mask = (1u8 << last.len()) - 1;
                // SAFETY: the active lanes cover exactly last.
                unsafe {
                    _mm512_mask_storeu_epi64(last.as_mut_ptr().cast(), mask, sums[windows.len()])
                };
            }
        }
    };
}

#[target_feature(enable = "avx512f")]
#[inline]
fn mul_add(sum: __m512i, a: __m512i, b: __m512i) -> __m512i {
    _mm512_add_epi64(sum, _mm512_mul_epu32(a, b))
}

define_product!(product, "avx512f,avx512ifma", _mm512_madd52lo_epu64);
define_product!(product_f, "avx512f", mul_add);

/// Move the large part of each carry one lane to the left, twice. This
/// leaves at most a single unit per column to propagate across a long run.
#[target_feature(enable = "avx512f,avx512ifma")]
pub(super) fn carry(out: &mut [u32], coef: &[u64], add_len: usize, carry_in: u64) -> u64 {
    const D: u64 = BASE / 16;
    const MAX_COEF: u64 = CHUNK_DIGITS as u64 * (BASE - 1).pow(2) + BASE - 1;
    const MAX_CARRY: u64 = CHUNK_DIGITS as u64 * BASE;
    const {
        assert!(BASE.is_multiple_of(16) && MAX_COEF < 1 << 55);
        assert!((MAX_COEF + BASE - 1 + MAX_CARRY) / BASE <= MAX_CARRY);
        assert!(MAX_CARRY + 3 * BASE < 1 << 31 && D < 1 << 20);
    }
    debug_assert!(carry_in <= MAX_CARRY && coef.iter().all(|&c| c <= MAX_COEF));
    assert_eq!(out.len(), coef.len());
    let zero = _mm512_setzero_si512();
    let base = _mm512_set1_epi64(BASE as i64);
    let lower = _mm512_set1_epi64((SCALE / D) as i64);
    let upper = _mm512_set1_epi64(SCALE.div_ceil(D) as i64);
    let mut first = _mm512_set1_epi64(carry_in as i64);
    let mut second = zero;
    let mut max = zero;
    let (blocks, tail) = out.as_chunks_mut::<8>();
    let n = blocks.len() * 8;
    for (k, (dst, src)) in blocks.iter_mut().zip(coef.as_chunks::<8>().0).enumerate() {
        // SAFETY: src contains eight u64 values.
        let c = unsafe { _mm512_loadu_si512(src.as_ptr().cast()) };
        // Dividing c>>4 by D gives the same integer quotient as c/BASE.
        // The reciprocal error is < (c>>4)/2^52 < 1, so 0 <= r < 2*BASE.
        // Both q and BASE fit in the low 32 bits consumed by mul_epu32.
        let q = _mm512_madd52hi_epu64(zero, _mm512_srli_epi64::<4>(c), lower);
        let r = _mm512_sub_epi64(c, _mm512_mul_epu32(q, base));
        let mut v = _mm512_add_epi64(r, _mm512_alignr_epi64::<7>(q, first));
        first = q;
        if 8 * k < add_len {
            let mask = ((1u32 << (add_len - 8 * k).min(8)) - 1) as u8;
            // SAFETY: dst contains eight initialized u32 values.
            let add = unsafe { _mm256_loadu_si256(dst.as_ptr().cast()) };
            v = _mm512_mask_add_epi64(v, mask, v, _mm512_cvtepu32_epi64(add));
        }
        // v < 2^31. Rounding up the reciprocal cannot change the quotient
        // because (v>>4)*D < 2^52. Shift the exact quotient one more column.
        let p = _mm512_madd52hi_epu64(zero, _mm512_srli_epi64::<4>(v), upper);
        let v = _mm512_sub_epi64(v, _mm512_mul_epu32(p, base));
        let z = _mm512_add_epi64(v, _mm512_alignr_epi64::<7>(p, second));
        second = p;
        max = _mm512_max_epu64(max, z);
        // SAFETY: dst holds eight u32 values. Each z is below BASE+178.
        unsafe { _mm256_storeu_si256(dst.as_mut_ptr().cast(), _mm512_cvtepi64_epi32(z)) };
    }
    // The last column has two contributions to the outgoing carry.
    // SAFETY: both representations contain 512 bits and allow every bit pattern.
    let lanes: [u64; 8] = unsafe { core::mem::transmute(_mm512_add_epi64(first, second)) };
    let mut carry = lanes[7];
    if _mm512_cmpge_epu64_mask(max, base) != 0 {
        carry += super::normalize_extra(blocks.as_flattened_mut());
    }
    super::carry_serial(tail, &coef[n..], add_len.saturating_sub(n), carry)
}

/// Format 16 whole columns. For `q_j = floor(c / 58^j)`, digit j is
/// `q_j - 58*q_(j+1)`. Packing in byte radix gives exactly
/// `c + (256-58)*(q_1 + 256*q_2 + 65536*q_3)`, which fits in 32 bits.
#[target_feature(enable = "avx2,avx512f,avx512ifma,avx512bw,avx512vbmi")]
pub(super) fn digits(rest: &[u32], body: &mut [[u8; 4]]) {
    assert!(rest.len() >= 16 && rest.len() == body.len());
    const ORDER: [u8; 64] = {
        let mut a = [0; 64];
        let mut i = 0;
        while i < 64 {
            a[i] = ((15 - i / 4) * 8 + 3 - i % 4) as u8;
            i += 1;
        }
        a
    };
    // For d=58^j, j=1..=3, c*(ceil(2^52/d)*d-2^52) < 58^7 < 2^52.
    // Thus the high half extracts each quotient exactly.
    const {
        assert!(58u64.pow(7) < SCALE);
    }
    let zero = _mm512_setzero_si512();
    // SAFETY: ORDER holds 64 bytes.
    let order = unsafe { _mm512_loadu_si512(ORDER.as_ptr().cast()) };
    // SAFETY: the mask enables only the 58 initialized alphabet bytes.
    let chars = unsafe { _mm512_maskz_loadu_epi8((1 << 58) - 1, ALPHABET.as_ptr().cast()) };
    let mut end = rest.len();
    loop {
        let start = end - 16;
        let src = &rest[start..end];
        let dst = &mut body[rest.len() - end..rest.len() - start];
        macro_rules! eight {
            ($offset:expr) => {{
                // SAFETY: src holds 16 u32 values, loaded in two halves.
                let c = _mm512_cvtepu32_epi64(unsafe {
                    _mm256_loadu_si256(src.as_ptr().add($offset).cast())
                });
                let q2 = _mm512_madd52hi_epu64(
                    zero,
                    c,
                    _mm512_set1_epi64(SCALE.div_ceil(58 * 58) as i64),
                );
                let q3 = _mm512_madd52hi_epu64(
                    zero,
                    c,
                    _mm512_set1_epi64(SCALE.div_ceil(58 * 58 * 58) as i64),
                );
                let lo = _mm512_madd52hi_epu64(
                    _mm512_slli_epi64::<8>(q2),
                    c,
                    _mm512_set1_epi64(SCALE.div_ceil(58) as i64),
                );
                let q = _mm512_add_epi64(lo, _mm512_slli_epi64::<16>(q3));
                _mm512_madd52lo_epu64(c, q, _mm512_set1_epi64(256 - 58))
            }};
        }
        let indices = _mm512_permutex2var_epi8(eight!(0), order, eight!(8));
        let ascii = _mm512_permutexvar_epi8(indices, chars);
        // SAFETY: dst contains 16 complete columns (64 bytes).
        unsafe { _mm512_storeu_si512(dst.as_mut_ptr().cast(), ascii) };
        if start == 0 {
            break;
        }
        // Overlap the last window. Repeated stores write identical characters.
        end = start.max(16);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{carry_chunk, poly_schoolbook, poly_schoolbook_portable};
    use super::*;
    use crate::encode::matrix::four_digits;

    fn available() -> bool {
        let yes = crate::cpu::ifma();
        if !yes {
            assert!(
                std::env::var_os("BASE58_REQUIRE_IFMA").is_none(),
                "no AVX-512 IFMA"
            );
            eprintln!("skipped: no AVX-512 IFMA");
        }
        yes
    }

    #[test]
    fn product_extremes() {
        if !available() {
            return;
        }
        let a = [4 * (BASE - 1) as u32; KARATSUBA_THRESHOLD];
        let b = a;
        for na in 0..=a.len() {
            for nb in 0..=b.len() {
                let mut want = [0u64; 2 * KARATSUBA_THRESHOLD];
                let mut got = [u64::MAX; 2 * KARATSUBA_THRESHOLD + 2];
                let n = na + nb;
                poly_schoolbook_portable(&mut want[..n], &a[..na], &b[..nb]);
                poly_schoolbook(&mut got[1..1 + n], &a[..na], &b[..nb]);
                assert_eq!(&got[1..1 + n], &want[..n], "{na} x {nb}");
                assert_eq!((got[0], got[1 + n]), (u64::MAX, u64::MAX));
            }
        }
    }

    #[test]
    fn carry_chains() {
        if !available() {
            return;
        }
        for len in [32, 33, 39, 40, 44, 88, 175, 350] {
            for start in [0, 7, 8, 15, len - 9] {
                // Estimating BASE / BASE with the downward reciprocal
                // produces zero. The second quotient is one, triggering
                // repair in the next lane and propagation to the very end.
                let mut coef = vec![BASE - 1; len];
                coef[start] = BASE;
                let mut out = vec![u32::MAX; len];
                assert_eq!(carry_chunk(&mut out, &coef, 0, 0), 1);
                assert!(out[..start].iter().all(|&x| u64::from(x) == BASE - 1));
                assert!(out[start..].iter().all(|&x| x == 0));
            }
            let coef = vec![CHUNK_DIGITS as u64 * (BASE - 1).pow(2) + BASE - 1; len];
            for add in [0, 7, 8, 9, len - 1, len] {
                let mut out = vec![BASE as u32 - 1; len];
                let initial = CHUNK_DIGITS as u64 * BASE;
                let last = carry_chunk(&mut out, &coef, add, initial);
                let mut c = initial;
                for (i, (&v, &d)) in coef.iter().zip(&out).enumerate() {
                    let value = v + c + if i < add { BASE - 1 } else { 0 };
                    assert_eq!(u64::from(d), value % BASE);
                    c = value / BASE;
                }
                assert_eq!(last, c);
            }
        }
    }

    #[test]
    fn digits_every_value() {
        if !available() {
            return;
        }
        if !crate::cpu::vbmi() {
            eprintln!("skipped: no AVX-512 VBMI");
            return;
        }
        const {
            assert!(BASE.is_multiple_of(16));
        }
        for first in (0..BASE as u32).step_by(16) {
            let cols = core::array::from_fn::<_, 16, _>(|i| first + i as u32);
            let mut got = [[0; 4]; 16];
            // SAFETY: IFMA and VBMI available.
            unsafe { digits(&cols, &mut got) };
            for (&c, bytes) in cols.iter().rev().zip(got) {
                assert_eq!(bytes, four_digits(u64::from(c)), "{c}");
            }
        }
    }

    /// Short case suitable for Miri, with partial rows, a cross-register
    /// carry chain, an overlapping output window and unaligned guard columns.
    #[test]
    fn boundaries() {
        if !available() {
            return;
        }
        for (na, nb) in [(16, 22), (22, 22), (43, 44), (44, 43)] {
            let a = [4 * (BASE as u32 - 1); 44];
            let b = core::array::from_fn::<_, 44, _>(|i| i as u32 * 177);
            let mut got = vec![0xA5; na + nb + 2];
            let mut want = got.clone();
            poly_schoolbook_portable(&mut want[1..1 + na + nb], &a[..na], &b[..nb]);
            poly_schoolbook(&mut got[1..1 + na + nb], &a[..na], &b[..nb]);
            assert_eq!(got, want);
        }
        let mut coef = [BASE - 1; 37];
        coef[7] = BASE;
        let mut out = [0; 37];
        assert_eq!(carry_chunk(&mut out, &coef, 17, 0), 1);
        assert_eq!(out[..7], [BASE as u32 - 1; 7]);
        assert_eq!(out[7..], [0; 30]);
        if crate::cpu::vbmi() {
            let cols = core::array::from_fn::<_, 25, _>(|i| (BASE as u32 - 1) * i as u32 / 24);
            let mut got = [[0xA5; 4]; 27];
            // SAFETY: IFMA and VBMI available.
            unsafe { digits(&cols, &mut got[1..26]) };
            for (&v, &bytes) in cols.iter().rev().zip(&got[1..26]) {
                assert_eq!(bytes, four_digits(u64::from(v)));
            }
            assert_eq!([got[0], got[26]], [[0xA5; 4]; 2]);
        }
    }
}
