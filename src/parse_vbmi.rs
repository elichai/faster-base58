//! Bitcoin alphabet parsing for explicitly targeted VBMI builds.

use crate::common::DIGITS;
use core::arch::x86_64::*;

/// Same panel layout as AVX2. Even a partial head writes complete 32-byte
/// panels, least significant group first. Invalid group values are unspecified.
#[target_feature(enable = "avx512f,avx512bw,avx512vbmi")]
pub(crate) fn parse(input: &[u8], groups: &mut [u32]) -> bool {
    assert!(groups.len() >= input.len().div_ceil(32) * 8);
    // SAFETY: the first 128 entries cover ASCII, in two 64-byte vectors.
    let (lo, hi) = unsafe {
        (
            _mm512_loadu_si512(DIGITS.as_ptr().cast()),
            _mm512_loadu_si512(DIGITS.as_ptr().add(64).cast()),
        )
    };
    // Each full block starts at its last byte and counts down.
    let reverse = _mm512_set_epi8(
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
        48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63,
    );
    let mut bad = _mm512_setzero_si512();
    let mut block = |raw, order| {
        // The permutation ignores bit 7. Retain it to reject non-ASCII aliases.
        let d = _mm512_permutex2var_epi8(lo, raw, hi);
        bad = _mm512_or_si512(bad, _mm512_or_si512(raw, d));
        // Even for 0xff sentinels, 255*59 fits i16 and 255*59*3365 fits i32.
        let rev = _mm512_permutexvar_epi8(order, d);
        let pairs = _mm512_maddubs_epi16(rev, _mm512_set1_epi16(0x3a01));
        _mm512_madd_epi16(pairs, _mm512_set1_epi32(0x0d24_0001))
    };
    let (head, full) = input.as_rchunks::<64>();
    let dst = groups.as_mut_ptr();
    for (i, bytes) in full.iter().rev().enumerate() {
        // SAFETY: the full input array is readable and each full block
        // has 16 writable groups by the length check. Both may be unaligned.
        unsafe {
            let g = block(_mm512_loadu_si512(bytes.as_ptr().cast()), reverse);
            _mm512_storeu_si512(dst.add(i * 16).cast(), g);
        }
    }
    let n = head.len();
    if n != 0 {
        // Load exactly n bytes, padding the rest with ASCII '1'. Adding
        // n to the reverse indices rotates modulo 64: n-1..0, then 63..n.
        let order = _mm512_add_epi8(reverse, _mm512_set1_epi8(n as i8));
        let store = if n <= 32 { 0xff } else { 0xffff };
        // SAFETY: 1 <= n < 64. Only the n live bytes and the remaining
        // one or two 32-character output panels have active mask bits.
        unsafe {
            let raw = _mm512_mask_loadu_epi8(
                _mm512_set1_epi8(b'1' as i8),
                (1u64 << n) - 1,
                head.as_ptr().cast(),
            );
            _mm512_mask_storeu_epi32(dst.add(full.len() * 16).cast(), store, block(raw, order));
        }
    }
    _mm512_movepi8_mask(bad) == 0
}
