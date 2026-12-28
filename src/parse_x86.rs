//! Shared Bitcoin alphabet parser for matrix and fixed-width decoding.
use core::arch::x86_64::*;

/// Low-nibble classes for [`parse_avx2`] (Muła and Lemire's nibble lookups). Bits 0-4
/// mark the low nibbles that are invalid after high nibble 3, 4, 5 or 7, 6, and any
/// other; bits 5 and 6 those whose digit is one lower again after high nibble 4 (past
/// 'I') and 6 (past 'l').
const LO: [u8; 16] = [
    0x1B, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x12, 0x31, 0x35, 0x3D, 0x75, 0x75, 0x77,
];
/// High-nibble classes, matching [`LO`].
const HI: [u8; 16] = [
    0x10, 0x10, 0x10, 0x01, 0x22, 0x04, 0x48, 0x04, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
];
/// Byte minus digit, by high nibble, before the corrections in [`LO`].
const OFF: [u8; 16] = [0, 0, 0, 49, 56, 58, 64, 65, 0, 0, 0, 0, 0, 0, 0, 0];

/// Map ASCII into least-significant-first groups of four digits.
/// Returns false for any invalid byte. All groups are written, including
/// the zero-padded high group. Invalid groups have unspecified values.
#[target_feature(enable = "avx2")]
pub(crate) fn parse_avx2(digits: &[u8], groups: &mut [u32]) -> bool {
    let n = digits.len();
    assert!(groups.len() >= 8 * n.div_ceil(32));
    let (full, rem) = (n / 32, n % 32);
    // SAFETY: each table has 16 bytes.
    let table =
        |t: &[u8; 16]| unsafe { _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr().cast())) };
    let (lo_classes, hi_classes, offsets) = (table(&LO), table(&HI), table(&OFF));
    let nibble = _mm256_set1_epi8(0x0F);
    let mut bad = _mm256_setzero_si256();
    let out = groups.as_mut_ptr();
    let mut block = |v: __m256i, k: usize| {
        // Digits: the byte minus its high nibble's offset, minus one more past a gap.
        // Digits of invalid bytes are unspecified; their class bits 0-4 are nonzero.
        let hi = _mm256_and_si256(_mm256_srli_epi16::<4>(v), nibble);
        let m = _mm256_and_si256(
            _mm256_shuffle_epi8(lo_classes, _mm256_and_si256(v, nibble)),
            _mm256_shuffle_epi8(hi_classes, hi),
        );
        bad = _mm256_or_si256(bad, m);
        let one_more = _mm256_min_epu8(
            _mm256_and_si256(m, _mm256_set1_epi8(0x60)),
            _mm256_set1_epi8(1),
        );
        let x = _mm256_sub_epi8(
            _mm256_sub_epi8(v, _mm256_shuffle_epi8(offsets, hi)),
            one_more,
        );
        // Pairs `58 x0 + x1`, then groups `3364 p0 + p1`, most significant first. The
        // permute reverses them: like `portable::parse`, the least significant group
        // comes first in memory.
        let p = _mm256_maddubs_epi16(x, _mm256_set1_epi16(0x013A));
        let g = _mm256_madd_epi16(p, _mm256_set1_epi32(0x0001_0D24));
        let g = _mm256_permutevar8x32_epi32(g, _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0));
        // SAFETY: block `k < n.div_ceil(32)` stores `groups[8 k..8 k + 8]`, in bounds by the
        // length check above.
        unsafe { _mm256_storeu_si256(out.add(8 * k).cast(), g) };
    };
    for k in 0..full {
        // SAFETY: block `k < full` loads `digits[n - 32 (k + 1)..n - 32 k]`.
        block(
            unsafe { _mm256_loadu_si256(digits.as_ptr().add(n - 32 * (k + 1)).cast()) },
            k,
        );
    }
    if rem != 0 {
        // '1' is digit 0, so padding on the left keeps the value.
        let mut head = [b'1'; 32];
        head[32 - rem..].copy_from_slice(&digits[..rem]);
        // SAFETY: `head` has 32 bytes.
        block(unsafe { _mm256_loadu_si256(head.as_ptr().cast()) }, full);
    }
    _mm256_testz_si256(bad, _mm256_set1_epi8(0x1F)) != 0
}

/// The same class bits and group order as `parse_avx2` on 16-byte blocks.
/// Only used for CT decoding below the AVX2 tier.
#[cfg(feature = "constant-time")]
#[target_feature(enable = "sse4.1")]
pub(crate) fn parse_sse41(digits: &[u8], groups: &mut [u32]) -> bool {
    // SAFETY: all three tables contain 16 bytes.
    let table = |t: &[u8; 16]| unsafe { _mm_loadu_si128(t.as_ptr().cast()) };
    let (lo, hi, off) = (table(&LO), table(&HI), table(&OFF));
    let mask = _mm_set1_epi8(15);
    let mut bad = _mm_setzero_si128();
    let mut block = |bytes: &[u8; 16], out: &mut [u32; 4]| {
        let v = table(bytes);
        let h = _mm_and_si128(_mm_srli_epi16::<4>(v), mask);
        let m = _mm_and_si128(
            _mm_shuffle_epi8(lo, _mm_and_si128(v, mask)),
            _mm_shuffle_epi8(hi, h),
        );
        bad = _mm_or_si128(bad, m);
        let extra = _mm_min_epu8(_mm_and_si128(m, _mm_set1_epi8(0x60)), _mm_set1_epi8(1));
        let x = _mm_sub_epi8(_mm_sub_epi8(v, _mm_shuffle_epi8(off, h)), extra);
        let pairs = _mm_maddubs_epi16(x, _mm_set1_epi16(0x013a));
        let g = _mm_madd_epi16(pairs, _mm_set1_epi32(0x0001_0d24));
        // SAFETY: four u32 lanes fit exactly.
        unsafe { _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_shuffle_epi32::<0x1b>(g)) };
    };
    let (head, full) = digits.as_rchunks::<16>();
    let (out, _) = groups.as_chunks_mut::<4>();
    assert!(out.len() >= digits.len().div_ceil(16));
    for (bytes, dst) in full.iter().rev().zip(out.iter_mut()) {
        block(bytes, dst);
    }
    if !head.is_empty() {
        let mut padded = [b'1'; 16];
        padded[16 - head.len()..].copy_from_slice(head);
        block(&padded, &mut out[full.len()]);
    }
    _mm_testz_si128(bad, _mm_set1_epi8(0x1f)) != 0
}
