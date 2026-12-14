//! Shared Bitcoin alphabet parser for matrix and fixed-width decoding.
use crate::common::DIGITS;
use core::arch::wasm32::*;

/// Digits of the bytes `'1'..=0x80`, indexed by `c - '1'`, in five 16-byte tables.
const TABLES: [[u8; 16]; 5] = {
    let mut t = [[0; 16]; 5];
    let mut i = 0;
    while i < 80 {
        t[i / 16][i % 16] = DIGITS[b'1' as usize + i];
        i += 1;
    }
    t
};

/// Parse from the right in groups of four, padded with leading ones.
/// Invalid input clears the return flag but still writes every group.
/// Writes all `4 * digits.len().div_ceil(16)` groups.
pub(crate) fn parse(digits: &[u8], groups: &mut [u32]) -> bool {
    let n = digits.len();
    let (full, rem) = (n / 16, n % 16);
    assert!(groups.len() >= 4 * n.div_ceil(16));
    let tables = TABLES.map(|t| {
        u8x16(
            t[0], t[1], t[2], t[3], t[4], t[5], t[6], t[7], t[8], t[9], t[10], t[11], t[12], t[13],
            t[14], t[15],
        )
    });
    let mut bad = u8x16_splat(0);
    let out = groups.as_mut_ptr();
    let mut block = |v: v128, k: usize| {
        // Bytes below '1' wrap to large indices; non-ASCII bytes give idx >= 80. Both
        // get 0xFF; `swizzle` gives 0 for indices of 16 or more.
        let idx = u8x16_sub(v, u8x16_splat(b'1'));
        let mut x = u8x16_ge(idx, u8x16_splat(80));
        for (i, &t) in tables.iter().enumerate() {
            x = v128_or(
                x,
                u8x16_swizzle(t, u8x16_sub(idx, u8x16_splat(16 * i as u8))),
            );
        }
        bad = v128_or(bad, x);
        // u16 lanes hold two digits, the more significant in the low byte: `58 x0 + x1`
        // (at most 255 * 59 < 2^15). Then u32 lanes, the more significant pair first.
        let p = i16x8_add(
            i16x8_mul(v128_and(x, u16x8_splat(0xFF)), u16x8_splat(58)),
            u16x8_shr(x, 8),
        );
        let g = i32x4_dot_i16x8(p, i32x4_splat(3364 | (1 << 16)));
        // The last group in memory is the least significant.
        // SAFETY: block `k` stores `groups[4 k..4 k + 4]`, with `k < n.div_ceil(16)`: in
        // bounds by the assert.
        unsafe { v128_store(out.add(4 * k).cast(), i32x4_shuffle::<3, 2, 1, 0>(g, g)) };
    };
    for k in 0..full {
        // SAFETY: block `k < full` loads `digits[n - 16 (k + 1)..n - 16 k]`.
        block(
            unsafe { v128_load(digits.as_ptr().add(n - 16 * (k + 1)).cast()) },
            k,
        );
    }
    if rem != 0 {
        // '1' is digit 0, so padding on the left keeps the value.
        let mut head = [b'1'; 16];
        head[16 - rem..].copy_from_slice(&digits[..rem]);
        // SAFETY: `head` has 16 bytes.
        block(unsafe { v128_load(head.as_ptr().cast()) }, full);
    }
    u8x16_bitmask(bad) == 0
}
