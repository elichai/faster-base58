//! Two-row products and four-column carries for little-endian `AArch64`.

use super::{BASE, CHUNK_DIGITS};
use core::arch::aarch64::*;

const SCALE: u64 = 1 << 54;
const MAX_COEF: u64 = CHUNK_DIGITS as u64 * (BASE - 1).pow(2) + BASE - 1;
const MAX_CARRY: u64 = CHUNK_DIGITS as u64 * BASE;
const LOWER: i32 = (SCALE / BASE) as i32;
const UPPER: i32 = SCALE.div_ceil(BASE) as i32;

pub(super) fn stripe<const ADD: bool>(out: &mut [u64], a: &[u32], b: &[u32]) {
    assert!(!b.is_empty() && b.len() <= 22 && out.len() == a.len() + b.len());
    let mut pad = [0u32; 25];
    pad[1..1 + b.len()].copy_from_slice(b);
    // SAFETY: NEON is enabled by the target cfg. Both lanes of each
    // input pair exist or the odd row is explicitly padded with zero.
    // The two four-word loads for each u=0..5 start at 4u and 4u+1,
    // ending within pad[..25]. Because b is nonempty, out has at least
    // a.len().next_multiple_of(2) initialized slots. The last pair is
    // therefore valid for both the overlapping read and the store.
    unsafe {
        let zero = vdupq_n_u64(0);
        let mut sums = [zero; 12];
        for (g, group) in a.chunks(2).enumerate() {
            let av = if group.len() == 2 {
                vld1_u32(group.as_ptr())
            } else {
                vcreate_u32(group[0] as u64)
            };
            // Lane j gets a[2g]*b[j] + a[2g+1]*b[j-1]. Spell
            // out the six groups so LLVM keeps the sums in registers
            // instead of copying the whole window through memory.
            macro_rules! mac {
                ($u:literal) => {{
                    let b0 = vld1q_u32(pad.as_ptr().add(1 + 4 * $u));
                    let b1 = vld1q_u32(pad.as_ptr().add(4 * $u));
                    let x = vmlal_lane_u32::<0>(sums[2 * $u], vget_low_u32(b0), av);
                    let y = vmlal_high_lane_u32::<0>(sums[2 * $u + 1], b0, av);
                    (
                        vmlal_lane_u32::<1>(x, vget_low_u32(b1), av),
                        vmlal_high_lane_u32::<1>(y, b1, av),
                    )
                }};
            }
            let (v0, v1) = mac!(0);
            let (v2, v3) = mac!(1);
            let (v4, v5) = mac!(2);
            let (v6, v7) = mac!(3);
            let (v8, v9) = mac!(4);
            let (v10, v11) = mac!(5);
            let ptr = out.as_mut_ptr().add(2 * g);
            let v = if ADD {
                vaddq_u64(v0, vld1q_u64(ptr))
            } else {
                v0
            };
            vst1q_u64(ptr, v);
            sums = [v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, zero];
        }
        // All overlapping contributions end before this tail. Each
        // vector below writes exactly two adjacent slots of tail.
        let mut tail = [0u64; 24];
        for (i, &v) in sums.iter().enumerate() {
            vst1q_u64(tail.as_mut_ptr().add(2 * i), v);
        }
        let dst = &mut out[a.len().next_multiple_of(2)..];
        dst.copy_from_slice(&tail[..dst.len()]);
    }
}

/// The first estimate uses two units of carry per high product so both
/// signed operands can be represented in 31 bits. The second is exact.
pub(super) fn carry(out: &mut [u32], coef: &[u64], add_len: usize, carry_in: u64) -> u64 {
    const {
        assert!(MAX_COEF < 2 * SCALE && (1 << 24) < 2 * BASE);
        assert!((MAX_COEF + MAX_CARRY).div_ceil(BASE) <= MAX_CARRY);
        assert!(SCALE.div_ceil(BASE) < 1 << 31);
        assert!(MAX_CARRY + 7 * BASE < 1 << 31);
        assert!((MAX_CARRY + 7 * BASE) * (UPPER as u64 * BASE - SCALE) < SCALE);
    }
    assert_eq!(out.len(), coef.len());
    debug_assert!(carry_in <= MAX_CARRY && coef.iter().all(|&c| c <= MAX_COEF));
    debug_assert!(add_len <= out.len() && out.len() <= 2 * CHUNK_DIGITS);
    let (blocks, tail) = out.as_chunks_mut::<4>();
    let n = blocks.len() * 4;
    let mut carry;
    // SAFETY: the module requires little-endian NEON. src is always four
    // initialized u64s, dst is always four initialized u32s, even when
    // the addend ends inside the group. All loads and stores are unaligned.
    unsafe {
        let mut first = vdupq_n_u32(carry_in as u32);
        let mut second = vdupq_n_u32(0);
        let mut max = vdupq_n_u32(0);
        let lane = vld1q_u32([0, 1, 2, 3].as_ptr());
        for (k, (dst, src)) in blocks.iter_mut().zip(coef.as_chunks::<4>().0).enumerate() {
            let a = vld1q_u64(src.as_ptr());
            let b = vld1q_u64(src.as_ptr().add(2));
            let lo = vmovn_high_u64(vmovn_u64(a), b);
            let hi = vshrn_high_n_u64::<24>(vshrn_n_u64::<24>(a), b);
            // q = 2*floor((c>>24)*LOWER / 2^31). The discarded bits lose
            // < 2^24/B < 2 units, the reciprocal < c/2^54 < 2 more,
            // and rounding down to an even integer < 2. Thus r < 6B.
            let half = vreinterpretq_u32_s32(vqdmulhq_n_s32(vreinterpretq_s32_u32(hi), LOWER));
            let r = vmlsq_n_u32(lo, half, 2 * BASE as u32);
            let q = vshlq_n_u32::<1>(half);
            let mut v = vaddq_u32(r, vextq_u32::<3>(first, q));
            first = q;
            if 4 * k < add_len {
                let mask = vcgtq_u32(vdupq_n_u32((add_len - 4 * k) as u32), lane);
                v = vaddq_u32(v, vandq_u32(mask, vld1q_u32(dst.as_ptr())));
            }
            // v < 182B < 2^31. The upward reciprocal is exact here since
            // v*(UPPER*B - SCALE) < SCALE. Neither high multiply saturates.
            let p = vshrq_n_u32::<23>(vreinterpretq_u32_s32(vqdmulhq_n_s32(
                vreinterpretq_s32_u32(v),
                UPPER,
            )));
            let z = vaddq_u32(vmlsq_n_u32(v, p, BASE as u32), vextq_u32::<3>(second, p));
            second = p;
            max = vmaxq_u32(max, z);
            vst1q_u32(dst.as_mut_ptr(), z);
        }
        carry = u64::from(vgetq_lane_u32::<3>(vaddq_u32(first, second)));
        if vmaxvq_u32(max) >= BASE as u32 {
            carry += super::normalize_extra(blocks.as_flattened_mut());
        }
    }
    super::carry_serial(tail, &coef[n..], add_len.saturating_sub(n), carry)
}
