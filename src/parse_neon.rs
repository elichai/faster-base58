//! Shared Bitcoin alphabet parser for matrix and fixed-width decoding.
use crate::common::DIGITS;
use core::arch::aarch64::*;

/// Digits of the bytes `'1'..='p'`, indexed by `c - '1'`.
const LOW: [u8; 64] = table::<64>(b'1');
/// Digits of the bytes `'q'..=0x80`, indexed by `c - 'q'`.
const HIGH: [u8; 16] = table::<16>(b'q');

const fn table<const N: usize>(first: u8) -> [u8; N] {
    let mut t = [0; N];
    let mut i = 0;
    while i < N {
        t[i] = DIGITS[first as usize + i];
        i += 1;
    }
    t
}

/// Parse from the right in groups of four, padded with leading ones.
/// Invalid input clears the return flag but still writes every group.
/// Writes all `4 * digits.len().div_ceil(16)` groups.
pub(crate) fn parse(digits: &[u8], groups: &mut [u32]) -> bool {
    let n = digits.len();
    let (full, rem) = (n / 16, n % 16);
    assert!(groups.len() >= 4 * n.div_ceil(16));
    // SAFETY: NEON is enabled at compile time (cfg on the module). Block `k < full`
    // loads `digits[n - 16 (k + 1)..n - 16 k]`, and the head loads a local array. Block
    // `k` stores `groups[4 k..4 k + 4]`, with `k < n.div_ceil(16)`: in bounds by the assert.
    unsafe {
        let low = vld1q_u8_x4(LOW.as_ptr());
        let high = vld1q_u8(HIGH.as_ptr());
        // Reverses the bytes, so each u32 lane holds one group, least significant digit first.
        const REV: [u8; 16] = [15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0];
        let rev = vld1q_u8(REV.as_ptr());
        const W1: [u8; 16] = [1, 58, 1, 58, 1, 58, 1, 58, 1, 58, 1, 58, 1, 58, 1, 58];
        let w1 = vld1q_u8(W1.as_ptr());
        const W2: [u16; 8] = [1, 3364, 1, 3364, 1, 3364, 1, 3364];
        let w2 = vld1q_u16(W2.as_ptr());
        let mut bad = vdupq_n_u8(0);
        let out = groups.as_mut_ptr();
        let mut block = |v: uint8x16_t, k: usize| {
            // Bytes below '1' wrap to large indices; non-ASCII bytes give idx >= 80. Both
            // keep 0xFF.
            let idx = vsubq_u8(v, vdupq_n_u8(b'1'));
            let x = vqtbx4q_u8(vdupq_n_u8(0xFF), low, idx);
            let x = vqtbx1q_u8(x, high, vsubq_u8(idx, vdupq_n_u8(64)));
            bad = vorrq_u8(bad, x);
            let x = vqtbl1q_u8(x, rev);
            // Pairs `x0 + 58 x1` (at most 255 * 59 < 2^16), then `p0 + 3364 p1`.
            let p = vpaddq_u16(
                vmull_u8(vget_low_u8(x), vget_low_u8(w1)),
                vmull_high_u8(x, w1),
            );
            let q = vpaddq_u32(
                vmull_u16(vget_low_u16(p), vget_low_u16(w2)),
                vmull_high_u16(p, w2),
            );
            vst1q_u32(out.add(4 * k), q);
        };
        for k in 0..full {
            block(vld1q_u8(digits.as_ptr().add(n - 16 * (k + 1))), k);
        }
        if rem != 0 {
            // '1' is digit 0, so padding on the left keeps the value.
            let mut head = [b'1'; 16];
            head[16 - rem..].copy_from_slice(&digits[..rem]);
            block(vld1q_u8(head.as_ptr()), full);
        }
        vmaxvq_u8(bad) < 0x80
    }
}
