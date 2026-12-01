//! The transform kernels with NEON intrinsics, four `i32` lanes per vector.
//!
//! Each computes exactly what its `portable.rs` counterpart computes, bit for bit:
//! `sqdmulh` + `vhsub` is the same exact Montgomery quotient as [`Prime::mont`], and
//! `sqdmulh` + `srshr` + `mls` is [`Prime::reduce`]. The `h = 2` and `h = 1` stages run
//! inside registers with `zip`/`uzp`, and sub-blocks of at most [`portable::L1_BLOCK`]
//! elements run depth-first to stay in L1 cache.

use core::arch::aarch64::*;

use super::Kernels;
use super::crt::GARNER;
use super::portable::{self, L1_BLOCK, inv_idx, reduces_x};
use super::tables::{PRIMES, Prime, S, Twiddles};

/// [`Prime::mont`]: `sqdmulh(a, w)` is `floor(a w / 2^31)`, and its difference with
/// `floor(m q / 2^31)` is even, because `a w = m q mod 2^32`. `sqdmulh` saturates only
/// for `-2^31 * -2^31`, which `mont`'s bounds exclude.
#[inline]
#[target_feature(enable = "neon")]
fn mont(a: int32x4_t, w: int32x4_t, wq: int32x4_t, q: int32x4_t) -> int32x4_t {
    let m = vmulq_s32(a, wq);
    vhsubq_s32(vqdmulhq_s32(a, w), vqdmulhq_s32(m, q))
}

/// [`Prime::reduce`].
#[inline]
#[target_feature(enable = "neon")]
fn reduce(x: int32x4_t, q: int32x4_t, v: int32x4_t) -> int32x4_t {
    vmlsq_s32(x, vrshrq_n_s32::<S>(vqdmulhq_s32(x, v)), q)
}

/// [`Prime::normalize`].
#[inline]
#[target_feature(enable = "neon")]
fn normalize(x: int32x4_t, q: int32x4_t) -> int32x4_t {
    vaddq_s32(x, vandq_s32(vshrq_n_s32::<31>(x), q))
}

/// [`Prime::balance`] for values in `(-q, q)`.
#[inline]
#[target_feature(enable = "neon")]
fn balance(x: int32x4_t, q: int32x4_t, h: int32x4_t, neg_h: int32x4_t) -> int32x4_t {
    // `gt` is `-1` where `x > h`, `lt` is `-1` where `x < -h`, so `gt - lt` is `-1`, `+1`, or `0`.
    let gt = vreinterpretq_s32_u32(vcgtq_s32(x, h));
    let lt = vreinterpretq_s32_u32(vcltq_s32(x, neg_h));
    vmlaq_s32(x, vsubq_s32(gt, lt), q)
}

/// Materializes chunk-local twiddles `local[(1 << s) + b] = zeta[(g << s) + b]` into
/// `local[1..L1_BLOCK]` for chunk base `g >= 1`.
#[inline]
#[target_feature(enable = "neon")]
fn fill_chunk_twiddles(local: &mut [i32; L1_BLOCK], tw: &Twiddles, g: usize, p: Prime) {
    let lo = tw.lo();
    let (qv, hv, neg_hv) = (
        vdupq_n_s32(p.q),
        vdupq_n_s32(p.q / 2),
        vdupq_n_s32(-(p.q / 2)),
    );
    let mut s = 0u32;
    let mut m = 1usize;
    while m < L1_BLOCK {
        let base = g << s;
        let dst = &mut local[m..2 * m];
        if base + m <= lo.len() {
            dst.copy_from_slice(&lo[base..base + m]);
        } else {
            // Guaranteed by the `tables.rs` compile-time assert: `(g + 1) * 8 <= FACTOR_LO_LEN`,
            // so `base + m > lo.len()` implies power-of-two `m >= 16`.
            debug_assert!(m >= 16 && m <= lo.len());
            let f = tw.get(base, p);
            let fq = p.wq(f);
            let (fv, fqv) = (vdupq_n_s32(f), vdupq_n_s32(fq));
            let sp = lo.as_ptr();
            let dp = dst.as_mut_ptr();
            for i in (0..m).step_by(8) {
                // SAFETY: `m` is a power of two >= 16 and `m <= lo.len()`, so `i + 8 <= m`.
                unsafe {
                    let w0 = vld1q_s32(sp.add(i));
                    let w1 = vld1q_s32(sp.add(i + 4));
                    let r0 = balance(mont(w0, fv, fqv, qv), qv, hv, neg_hv);
                    let r1 = balance(mont(w1, fv, fqv, qv), qv, hv, neg_hv);
                    vst1q_s32(dp.add(i), r0);
                    vst1q_s32(dp.add(i + 4), r1);
                }
            }
        }
        s += 1;
        m *= 2;
    }
}

#[inline]
#[target_feature(enable = "neon")]
fn zip1_64(a: int32x4_t, b: int32x4_t) -> int32x4_t {
    vreinterpretq_s32_s64(vzip1q_s64(
        vreinterpretq_s64_s32(a),
        vreinterpretq_s64_s32(b),
    ))
}

#[inline]
#[target_feature(enable = "neon")]
fn zip2_64(a: int32x4_t, b: int32x4_t) -> int32x4_t {
    vreinterpretq_s32_s64(vzip2q_s64(
        vreinterpretq_s64_s32(a),
        vreinterpretq_s64_s32(b),
    ))
}

// The kernels. This module only builds with `target_feature = "neon"`, so calling the
// `#[target_feature(enable = "neon")]` bodies is sound.

pub(crate) fn load(dst: &mut [i32], limbs: &[u64], p: Prime) {
    // SAFETY: NEON is enabled for this build.
    unsafe { load_neon(dst, limbs, p) }
}

pub(crate) fn forward(a: &mut [i32], p: Prime, tw: &Twiddles) {
    // SAFETY: NEON is enabled for this build.
    unsafe { forward_neon::<false>(a, p, tw) }
}

pub(crate) fn forward_nega(a: &mut [i32], p: Prime, tw: &Twiddles) {
    // SAFETY: NEON is enabled for this build.
    unsafe { forward_neon::<true>(a, p, tw) }
}

pub(crate) fn inverse(a: &mut [i32], p: Prime, tw: &Twiddles) {
    // SAFETY: NEON is enabled for this build.
    unsafe { inverse_neon::<false>(a, p, tw) }
}

pub(crate) fn inverse_nega(a: &mut [i32], p: Prime, tw: &Twiddles) {
    // SAFETY: NEON is enabled for this build.
    unsafe { inverse_neon::<true>(a, p, tw) }
}

pub(crate) fn pointwise(a: &mut [i32], b: &[i32], p: Prime) {
    // SAFETY: NEON is enabled for this build.
    unsafe { pointwise_neon(a, b, p) }
}

pub(crate) fn square(a: &mut [i32], p: Prime) {
    // SAFETY: NEON is enabled for this build.
    unsafe { square_neon(a, p) }
}

pub(crate) fn garner(r: [&mut [i32]; 3]) {
    // SAFETY: NEON is enabled for this build.
    unsafe { garner_neon(r) }
}

/// Two-prime Garner preprocessing: replace residues in `(-q1, q1)` and `(-q2, q2)`
/// with `r1` in `[0, q1)` and `v2 = (r2 - r1) / q1 mod q2` in `[0, q2)`.
/// Both slices must have the same length, divisible by four.
pub(super) fn garner_two(r1: &mut [i32], r2: &mut [i32]) {
    // SAFETY: NEON is enabled for this build.
    unsafe { garner_two_neon(r1, r2) }
}

pub(crate) fn load_add(dst: &mut [i32], limbs: &[u64], p: Prime, sub: bool) {
    // SAFETY: NEON is enabled for this build.
    unsafe { load_add_neon(dst, limbs, p, sub) }
}

pub(crate) fn fold_sub(dst: &mut [i32], src: &[i32], start: usize, neg: bool, p: Prime) {
    // SAFETY: NEON is enabled for this build.
    unsafe { fold_sub_neon(dst, src, start, neg, p) }
}

pub(crate) fn halves(lo: &mut [i32], hi: &mut [i32], p: Prime) {
    // SAFETY: NEON is enabled for this build.
    unsafe { halves_neon(lo, hi, p) }
}

pub(crate) fn pair(r: &mut [i32], m: usize, p: Prime) {
    // SAFETY: NEON is enabled for this build.
    unsafe { pair_neon(r, m, p) }
}

#[target_feature(enable = "neon")]
fn load_neon(dst: &mut [i32], limbs: &[u64], p: Prime) {
    let m = 2 * limbs.len();
    assert!(dst.len() >= m);
    let (dst, tail) = dst.split_at_mut(m);
    let (full, rest) = dst.as_chunks_mut::<4>();
    let (pairs, last) = limbs.as_chunks::<2>();
    let (qv, vv, r32) = (vdupq_n_s32(p.q), vdupq_n_s32(p.v), vdupq_n_s32(p.r32));
    for (dst, src) in full.iter_mut().zip(pairs) {
        // SAFETY: two limbs hold four `u32` halves (little-endian, so low half first),
        // and the output chunk holds four lanes.
        unsafe {
            let x = vreinterpretq_s32_u32(vld1q_u32(src.as_ptr().cast()));
            let x = vaddq_s32(x, vandq_s32(vshrq_n_s32::<31>(x), r32));
            vst1q_s32(dst.as_mut_ptr(), reduce(x, qv, vv));
        }
    }
    if let ([lo, hi], [l]) = (rest, last) {
        *lo = portable::load_one(*l as u32, p);
        *hi = portable::load_one((*l >> 32) as u32, p);
    }
    tail.fill(0);
}

#[inline]
#[target_feature(enable = "neon")]
fn forward_chunk<const ALL_TWIDDLES: bool>(
    chunk: &mut [i32],
    h: usize,
    cbase: usize,
    stage: u32,
    p: Prime,
    zeta: &[i32],
) {
    let mut ch = h;
    let mut cstage = stage;
    let mut cbase = cbase;
    while ch >= 4 {
        forward_stage_dispatch::<ALL_TWIDDLES>(chunk, ch, cbase, cstage, p, zeta);
        cstage += 1;
        ch /= 2;
        cbase *= 2;
    }
    // Fused h = 2 and h = 1 stages.
    if reduces_x(cstage) {
        forward_last2::<ALL_TWIDDLES, true>(chunk, cbase, p, zeta);
    } else {
        forward_last2::<ALL_TWIDDLES, false>(chunk, cbase, p, zeta);
    }
}

#[target_feature(enable = "neon")]
fn forward_neon<const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
    let n = a.len();
    let need = if NEGA { n } else { n / 2 };
    assert!(n.is_power_of_two() && n >= 8 && tw.len() >= need);
    let lo = tw.lo();
    let mut stage = 0u32;
    let mut h = n / 2;
    let mut base = usize::from(NEGA);
    while 2 * h > L1_BLOCK {
        forward_stage_dispatch::<NEGA>(a, h, base, stage, p, lo);
        stage += 1;
        h /= 2;
        base *= 2;
    }
    let chunk_size = 2 * h;
    if need <= lo.len() {
        for (k, chunk) in a.chunks_exact_mut(chunk_size).enumerate() {
            let g = base + k;
            if !NEGA && k == 0 {
                forward_chunk::<false>(chunk, h, g, stage, p, lo);
            } else {
                forward_chunk::<true>(chunk, h, g, stage, p, lo);
            }
        }
    } else {
        let shift1 = h.trailing_zeros();
        let mut local = [0i32; L1_BLOCK];
        for (k, chunk) in a.chunks_exact_mut(chunk_size).enumerate() {
            let g = base + k;
            if ((g + 1) << shift1) <= lo.len() {
                if !NEGA && k == 0 {
                    forward_chunk::<false>(chunk, h, g, stage, p, lo);
                } else {
                    forward_chunk::<true>(chunk, h, g, stage, p, lo);
                }
            } else {
                fill_chunk_twiddles(&mut local, tw, g, p);
                forward_chunk::<true>(chunk, h, 1, stage, p, &local);
            }
        }
    }
}

#[inline]
#[target_feature(enable = "neon")]
fn forward_stage_dispatch<const ALL_TWIDDLES: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    stage: u32,
    p: Prime,
    zeta: &[i32],
) {
    if reduces_x(stage) {
        forward_stage::<ALL_TWIDDLES, true>(a, h, base, p, zeta);
    } else {
        forward_stage::<ALL_TWIDDLES, false>(a, h, base, p, zeta);
    }
}

/// One CT forward stage for `h >= 4` (`h` a multiple of 4, `a.len()` a multiple of `2 h`).
#[inline]
#[target_feature(enable = "neon")]
fn forward_stage<const ALL_TWIDDLES: bool, const RX: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    p: Prime,
    zeta: &[i32],
) {
    let n = a.len();
    let blocks = n / (2 * h);
    assert!(
        h >= 4 && h.is_multiple_of(4) && n.is_multiple_of(2 * h) && base + blocks <= zeta.len()
    );
    let (qv, vv) = (vdupq_n_s32(p.q), vdupq_n_s32(p.v));
    let ptr = a.as_mut_ptr();
    let start = if !ALL_TWIDDLES {
        for j in (0..h).step_by(4) {
            // SAFETY: `j + h + 4 <= 2 * h <= n`.
            unsafe {
                let (px, py) = (ptr.add(j), ptr.add(j + h));
                let (mut x, mut y) = (vld1q_s32(px), vld1q_s32(py));
                if RX {
                    x = reduce(x, qv, vv);
                    y = reduce(y, qv, vv);
                }
                vst1q_s32(px, vaddq_s32(x, y));
                vst1q_s32(py, vsubq_s32(x, y));
            }
        }
        1
    } else {
        0
    };
    for b in start..blocks {
        let w_scalar = zeta[base + b];
        let w = vdupq_n_s32(w_scalar);
        let wq = vdupq_n_s32(p.wq(w_scalar));
        let s = b * (2 * h);
        for j in (0..h).step_by(4) {
            // SAFETY: `s + j + h + 4 <= n`.
            unsafe {
                let (px, py) = (ptr.add(s + j), ptr.add(s + j + h));
                let x = vld1q_s32(px);
                let x = if RX { reduce(x, qv, vv) } else { x };
                let t = mont(vld1q_s32(py), w, wq, qv);
                vst1q_s32(px, vaddq_s32(x, t));
                vst1q_s32(py, vsubq_s32(x, t));
            }
        }
    }
}

/// Fused CT forward stages `h = 2` (reduces x if `RX2`) and `h = 1` (reduces x if `!RX2`,
/// always reduces outputs), operating on 8 elements at a time.
#[inline]
#[target_feature(enable = "neon")]
fn forward_last2<const ALL_TWIDDLES: bool, const RX2: bool>(
    a: &mut [i32],
    base2: usize,
    p: Prime,
    zeta: &[i32],
) {
    let n = a.len();
    assert!(n.is_multiple_of(8) && 2 * base2 + n / 2 <= zeta.len());
    let (qv, vv, qinv) = (vdupq_n_s32(p.q), vdupq_n_s32(p.v), vdupq_n_s32(p.qinv));
    let ptr = a.as_mut_ptr();
    let base1 = 2 * base2;
    let start_i = if !ALL_TWIDDLES {
        // First 8 elements: h = 2 blocks 0 (w = 1) and 1 (zeta[1]);
        // h = 1 blocks 0 (w = 1), 1 (zeta[1]), 2 (zeta[2]), 3 (zeta[3]).
        // SAFETY: `n >= 8`, `zeta.len() >= 4`.
        unsafe {
            let (v0, v1) = (vld1q_s32(ptr), vld1q_s32(ptr.add(4)));
            let (x, y) = (zip1_64(v0, v1), zip2_64(v0, v1));
            // Lane 0, 1 belong to block 0 (w = 1); lane 2, 3 belong to block 1 (zeta[1]).
            let x0 = if RX2 { reduce(x, qv, vv) } else { x };
            let y_red = if RX2 { reduce(y, qv, vv) } else { y };
            let w2 = vdupq_n_s32(zeta[1]);
            let w2q = vmulq_s32(w2, qinv);
            let y_mul = mont(y, w2, w2q, qv);
            let t = vreinterpretq_s32_s64(vcombine_s64(
                vget_low_s64(vreinterpretq_s64_s32(y_red)),
                vget_high_s64(vreinterpretq_s64_s32(y_mul)),
            ));
            let (x, y) = (vaddq_s32(x0, t), vsubq_s32(x0, t));
            let (v0, v1) = (zip1_64(x, y), zip2_64(x, y));
            // h = 1: lanes 0..4 hold pairs 0, 1, 2, 3. Lane 0 uses w = 1, lanes 1..3 use zeta[1..4].
            let (x, y) = (vuzp1q_s32(v0, v1), vuzp2q_s32(v0, v1));
            let x0 = if !RX2 { reduce(x, qv, vv) } else { x };
            let y_red = if !RX2 { reduce(y, qv, vv) } else { y };
            let w1 = vld1q_s32(zeta.as_ptr());
            let y_mul = mont(y, w1, vmulq_s32(w1, qinv), qv);
            let t = vsetq_lane_s32::<0>(vgetq_lane_s32::<0>(y_red), y_mul);
            let (s, d) = (
                reduce(vaddq_s32(x0, t), qv, vv),
                reduce(vsubq_s32(x0, t), qv, vv),
            );
            vst1q_s32(ptr, vzip1q_s32(s, d));
            vst1q_s32(ptr.add(4), vzip2q_s32(s, d));
        }
        8
    } else {
        0
    };
    let zptr = zeta.as_ptr();
    for i in (start_i..n).step_by(8) {
        let b2 = base2 + i / 4;
        let b1 = base1 + i / 2;
        // SAFETY: `i + 8 <= n`, `b2 + 2 <= zeta.len()`, `b1 + 4 <= zeta.len()`.
        unsafe {
            let (v0, v1) = (vld1q_s32(ptr.add(i)), vld1q_s32(ptr.add(i + 4)));
            // h = 2: 2 blocks of 4 elements; twiddles `[z[b2], z[b2], z[b2+1], z[b2+1]]`.
            let (x, y) = (zip1_64(v0, v1), zip2_64(v0, v1));
            let w2_lo = vld1_s32(zptr.add(b2));
            let w2 = vzip1q_s32(vcombine_s32(w2_lo, w2_lo), vcombine_s32(w2_lo, w2_lo));
            let x0 = if RX2 { reduce(x, qv, vv) } else { x };
            let t = mont(y, w2, vmulq_s32(w2, qinv), qv);
            let (x, y) = (vaddq_s32(x0, t), vsubq_s32(x0, t));
            let (v0, v1) = (zip1_64(x, y), zip2_64(x, y));
            // h = 1: 4 blocks of 2 elements; twiddles `zeta[b1..b1+4]`.
            let (x, y) = (vuzp1q_s32(v0, v1), vuzp2q_s32(v0, v1));
            let w1 = vld1q_s32(zptr.add(b1));
            let x0 = if !RX2 { reduce(x, qv, vv) } else { x };
            let t = mont(y, w1, vmulq_s32(w1, qinv), qv);
            let (s, d) = (
                reduce(vaddq_s32(x0, t), qv, vv),
                reduce(vsubq_s32(x0, t), qv, vv),
            );
            vst1q_s32(ptr.add(i), vzip1q_s32(s, d));
            vst1q_s32(ptr.add(i + 4), vzip2q_s32(s, d));
        }
    }
}

#[inline]
#[target_feature(enable = "neon")]
fn inverse_chunk<const ALL_TWIDDLES: bool>(
    chunk: &mut [i32],
    top_g: usize,
    p: Prime,
    zeta: &[i32],
) {
    let chunk_size = chunk.len();
    let shift1 = (chunk_size / 2).trailing_zeros();
    let base1 = top_g << shift1;
    let base2 = base1 >> 1;
    inverse_first2::<ALL_TWIDDLES>(chunk, base1, base2, p, zeta);
    let mut h = 4usize;
    let mut shift = shift1 - 2;
    while h < chunk_size {
        let cbase = top_g << shift;
        inverse_stage::<ALL_TWIDDLES>(chunk, h, cbase, p, zeta);
        h *= 2;
        shift = shift.saturating_sub(1);
    }
}

#[target_feature(enable = "neon")]
fn inverse_neon<const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
    let n = a.len();
    let need = if NEGA { n } else { n / 2 };
    assert!(n.is_power_of_two() && n >= 8 && tw.len() >= need);
    let lo = tw.lo();
    let chunk_size = n.min(L1_BLOCK);
    let top_blocks = n / chunk_size;
    let top_base = if NEGA { top_blocks } else { 0 };
    if need <= lo.len() {
        for (k, chunk) in a.chunks_exact_mut(chunk_size).enumerate() {
            let g = top_base + k;
            if !NEGA && k == 0 {
                inverse_chunk::<false>(chunk, g, p, lo);
            } else {
                inverse_chunk::<true>(chunk, g, p, lo);
            }
        }
    } else {
        let shift1 = (chunk_size / 2).trailing_zeros();
        let mut local = [0i32; L1_BLOCK];
        for (k, chunk) in a.chunks_exact_mut(chunk_size).enumerate() {
            let g = top_base + k;
            if ((g + 1) << shift1) <= lo.len() {
                if !NEGA && k == 0 {
                    inverse_chunk::<false>(chunk, g, p, lo);
                } else {
                    inverse_chunk::<true>(chunk, g, p, lo);
                }
            } else {
                fill_chunk_twiddles(&mut local, tw, inv_idx(g), p);
                inverse_chunk::<true>(chunk, 1, p, &local);
            }
        }
    }
    let mut h = chunk_size;
    let mut blocks = n / (2 * h);
    while h < n {
        let base = if NEGA { blocks } else { 0 };
        inverse_stage::<NEGA>(a, h, base, p, lo);
        h *= 2;
        blocks /= 2;
    }
}

/// Fused GS inverse stages `h = 1` and `h = 2` on `a`, 8 elements at a time.
#[inline]
#[target_feature(enable = "neon")]
fn inverse_first2<const ALL_TWIDDLES: bool>(
    a: &mut [i32],
    base1: usize,
    base2: usize,
    p: Prime,
    zeta: &[i32],
) {
    let n = a.len();
    assert!(n.is_multiple_of(8) && base1 + n / 2 <= zeta.len());
    let (qv, vv, qinv) = (vdupq_n_s32(p.q), vdupq_n_s32(p.v), vdupq_n_s32(p.qinv));
    let ptr = a.as_mut_ptr();
    let start_i = if !ALL_TWIDDLES {
        // First 8 elements:
        // h = 1: b = 0 (w = 1), b = 1 (inv = 1), b = 2 (inv = 3), b = 3 (inv = 2).
        // h = 2: b = 0 (w = 1), b = 1 (inv = 1).
        // SAFETY: `n >= 8`, `zeta.len() >= 4`.
        unsafe {
            let (v0, v1) = (vld1q_s32(ptr), vld1q_s32(ptr.add(4)));
            let (u, v) = (vuzp1q_s32(v0, v1), vuzp2q_s32(v0, v1));
            let sum = reduce(vaddq_s32(u, v), qv, vv);
            let dif0 = reduce(vsubq_s32(u, v), qv, vv);
            let w1_arr = [0, zeta[1], zeta[3], zeta[2]];
            let w1 = vld1q_s32(w1_arr.as_ptr());
            let dif_mul = mont(vsubq_s32(v, u), w1, vmulq_s32(w1, qinv), qv);
            let dif = vsetq_lane_s32::<0>(vgetq_lane_s32::<0>(dif0), dif_mul);
            let (v0, v1) = (vzip1q_s32(sum, dif), vzip2q_s32(sum, dif));
            // h = 2: lanes 0, 1 use w = 1; lanes 2, 3 use zeta[1].
            let (u, v) = (zip1_64(v0, v1), zip2_64(v0, v1));
            let sum = reduce(vaddq_s32(u, v), qv, vv);
            let dif0 = reduce(vsubq_s32(u, v), qv, vv);
            let w2 = vdupq_n_s32(zeta[1]);
            let dif_mul = mont(vsubq_s32(v, u), w2, vmulq_s32(w2, qinv), qv);
            let dif = vreinterpretq_s32_s64(vcombine_s64(
                vget_low_s64(vreinterpretq_s64_s32(dif0)),
                vget_high_s64(vreinterpretq_s64_s32(dif_mul)),
            ));
            vst1q_s32(ptr, zip1_64(sum, dif));
            vst1q_s32(ptr.add(4), zip2_64(sum, dif));
        }
        8
    } else {
        0
    };
    let zptr = zeta.as_ptr();
    for i in (start_i..n).step_by(8) {
        // Within any 4 consecutive blocks starting at a multiple of 4 (b1 = base1 + i / 2 >= 4),
        // all 4 lie in the same dyadic interval [m, 2m), so inv_idx reverses them in place:
        // [inv(b1), inv(b1+1), inv(b1+2), inv(b1+3)] = [idx+3, idx+2, idx+1, idx] where idx = inv(b1+3).
        // Similarly for h = 2: [inv(b2), inv(b2+1)] = [idx2+1, idx2] where idx2 = inv(b2+1).
        let b1 = base1 + i / 2;
        let b2 = base2 + i / 4;
        let idx1 = inv_idx(b1 + 3);
        let idx2 = inv_idx(b2 + 1);
        // SAFETY: `i + 8 <= n`, `idx1 + 4 <= zeta.len()`, `idx2 + 2 <= zeta.len()`.
        unsafe {
            let (v0, v1) = (vld1q_s32(ptr.add(i)), vld1q_s32(ptr.add(i + 4)));
            // h = 1: reverse 4 contiguous twiddles from `zeta[idx1..idx1+4]`.
            let (u, v) = (vuzp1q_s32(v0, v1), vuzp2q_s32(v0, v1));
            let w1_raw = vld1q_s32(zptr.add(idx1));
            let w1 = vextq_s32::<2>(vrev64q_s32(w1_raw), vrev64q_s32(w1_raw));
            let sum = reduce(vaddq_s32(u, v), qv, vv);
            let dif = mont(vsubq_s32(v, u), w1, vmulq_s32(w1, qinv), qv);
            let (v0, v1) = (vzip1q_s32(sum, dif), vzip2q_s32(sum, dif));
            // h = 2: load `[z[idx2], z[idx2+1]]`, reverse and duplicate each -> `[z[idx2+1], z[idx2+1], z[idx2], z[idx2]]`.
            let (u, v) = (zip1_64(v0, v1), zip2_64(v0, v1));
            let w2_pair = vrev64_s32(vld1_s32(zptr.add(idx2)));
            let w2_dup = vcombine_s32(w2_pair, w2_pair);
            let w2 = vzip1q_s32(w2_dup, w2_dup);
            let sum = reduce(vaddq_s32(u, v), qv, vv);
            let dif = mont(vsubq_s32(v, u), w2, vmulq_s32(w2, qinv), qv);
            vst1q_s32(ptr.add(i), zip1_64(sum, dif));
            vst1q_s32(ptr.add(i + 4), zip2_64(sum, dif));
        }
    }
}

/// One GS inverse stage for `h >= 4` (`h` a multiple of 4, `a.len()` a multiple of `2 h`).
#[inline]
#[target_feature(enable = "neon")]
fn inverse_stage<const ALL_TWIDDLES: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    p: Prime,
    zeta: &[i32],
) {
    let n = a.len();
    let blocks = n / (2 * h);
    assert!(
        h >= 4 && h.is_multiple_of(4) && n.is_multiple_of(2 * h) && base + blocks <= zeta.len()
    );
    let (qv, vv) = (vdupq_n_s32(p.q), vdupq_n_s32(p.v));
    let ptr = a.as_mut_ptr();
    let start = if !ALL_TWIDDLES {
        for j in (0..h).step_by(4) {
            // SAFETY: `j + h + 4 <= 2 * h <= n`.
            unsafe {
                let (px, py) = (ptr.add(j), ptr.add(j + h));
                let (u, v) = (vld1q_s32(px), vld1q_s32(py));
                vst1q_s32(px, reduce(vaddq_s32(u, v), qv, vv));
                vst1q_s32(py, reduce(vsubq_s32(u, v), qv, vv));
            }
        }
        1
    } else {
        0
    };
    for b in start..blocks {
        let w_scalar = zeta[inv_idx(base + b)];
        let w = vdupq_n_s32(w_scalar);
        let wq = vdupq_n_s32(p.wq(w_scalar));
        let s = b * (2 * h);
        for j in (0..h).step_by(4) {
            // SAFETY: `s + j + h + 4 <= n`.
            unsafe {
                let (px, py) = (ptr.add(s + j), ptr.add(s + j + h));
                let (u, v) = (vld1q_s32(px), vld1q_s32(py));
                vst1q_s32(px, reduce(vaddq_s32(u, v), qv, vv));
                vst1q_s32(py, mont(vsubq_s32(v, u), w, wq, qv));
            }
        }
    }
}

#[target_feature(enable = "neon")]
fn pointwise_neon(a: &mut [i32], b: &[i32], p: Prime) {
    let n = a.len();
    assert!(n == b.len() && n.is_multiple_of(4));
    let (k, kq) = p.scale(n);
    let (qv, qinv) = (vdupq_n_s32(p.q), vdupq_n_s32(p.qinv));
    let (k, kq) = (vdupq_n_s32(k), vdupq_n_s32(kq));
    for i in (0..n).step_by(4) {
        // SAFETY: `i + 4 <= n` for both slices.
        unsafe {
            let x = vld1q_s32(a.as_ptr().add(i));
            let y = vld1q_s32(b.as_ptr().add(i));
            let c = mont(x, y, vmulq_s32(y, qinv), qv);
            vst1q_s32(a.as_mut_ptr().add(i), mont(c, k, kq, qv));
        }
    }
}

#[target_feature(enable = "neon")]
fn square_neon(a: &mut [i32], p: Prime) {
    let n = a.len();
    assert!(n.is_multiple_of(4));
    let (k, kq) = p.scale(n);
    let (qv, qinv) = (vdupq_n_s32(p.q), vdupq_n_s32(p.qinv));
    let (k, kq) = (vdupq_n_s32(k), vdupq_n_s32(kq));
    for i in (0..n).step_by(4) {
        // SAFETY: `i + 4 <= n`.
        unsafe {
            let x = vld1q_s32(a.as_ptr().add(i));
            let c = mont(x, x, vmulq_s32(x, qinv), qv);
            vst1q_s32(a.as_mut_ptr().add(i), mont(c, k, kq, qv));
        }
    }
}

#[target_feature(enable = "neon")]
fn garner_neon([r1, r2, r3]: [&mut [i32]; 3]) {
    let n = r1.len();
    assert!(n == r2.len() && n == r3.len() && n.is_multiple_of(4));
    let [p1, p2, p3] = PRIMES;
    let (q1, q2, q3) = (vdupq_n_s32(p1.q), vdupq_n_s32(p2.q), vdupq_n_s32(p3.q));
    let g = GARNER;
    let (c12, c12q) = (vdupq_n_s32(g.c12), vdupq_n_s32(g.c12q));
    let (c13, c13q) = (vdupq_n_s32(g.c13), vdupq_n_s32(g.c13q));
    let (c23, c23q) = (vdupq_n_s32(g.c23), vdupq_n_s32(g.c23q));
    for i in (0..n).step_by(4) {
        // SAFETY: `i + 4 <= n` for all three slices.
        unsafe {
            // Only `a` is normalized, as in `portable::garner`.
            let a = normalize(vld1q_s32(r1.as_ptr().add(i)), q1);
            let b = vld1q_s32(r2.as_ptr().add(i));
            let c = vld1q_s32(r3.as_ptr().add(i));
            let v2 = normalize(mont(vsubq_s32(b, a), c12, c12q, q2), q2);
            let t = mont(vsubq_s32(c, a), c13, c13q, q3);
            let v3 = normalize(mont(vsubq_s32(t, v2), c23, c23q, q3), q3);
            vst1q_s32(r1.as_mut_ptr().add(i), a);
            vst1q_s32(r2.as_mut_ptr().add(i), v2);
            vst1q_s32(r3.as_mut_ptr().add(i), v3);
        }
    }
}

#[target_feature(enable = "neon")]
fn garner_two_neon(r1: &mut [i32], r2: &mut [i32]) {
    let n = r1.len();
    assert!(n == r2.len() && n.is_multiple_of(4));
    let [p1, p2, _] = PRIMES;
    let (q1, q2) = (vdupq_n_s32(p1.q), vdupq_n_s32(p2.q));
    let (c12, c12q) = (vdupq_n_s32(GARNER.c12), vdupq_n_s32(GARNER.c12q));
    for i in (0..n).step_by(4) {
        // SAFETY: equal lengths divisible by four give `i + 4 <= n` in both slices.
        unsafe {
            let a = normalize(vld1q_s32(r1.as_ptr().add(i)), q1);
            let b = vld1q_s32(r2.as_ptr().add(i));
            // `-(q1 + q2) < b - a < q2`, and `q1 + q2 < 2^31`, so subtraction
            // fits i32. The balanced c12 lets mont take this difference directly:
            // its output has magnitude below 0.75 q2 and needs one normalization.
            let v2 = normalize(mont(vsubq_s32(b, a), c12, c12q, q2), q2);
            vst1q_s32(r1.as_mut_ptr().add(i), a);
            vst1q_s32(r2.as_mut_ptr().add(i), v2);
        }
    }
}

/// The 32-bit halves of limbs `i / 2` to `i / 2 + 1` as `c mod q` with magnitude below
/// `2^31` (`portable::lift`).
///
/// # Safety
///
/// `src` must have `i + 4` readable `u32`s.
#[inline]
#[target_feature(enable = "neon")]
unsafe fn lift4(src: *const u32, i: usize, r32: int32x4_t) -> int32x4_t {
    // SAFETY: the caller's contract.
    let x = vreinterpretq_s32_u32(unsafe { vld1q_u32(src.add(i)) });
    vaddq_s32(x, vandq_s32(vshrq_n_s32::<31>(x), r32))
}

#[target_feature(enable = "neon")]
fn load_add_neon(dst: &mut [i32], limbs: &[u64], p: Prime, sub: bool) {
    let m = 2 * limbs.len();
    assert!(dst.len() >= m);
    let (full, rest) = dst[..m].as_chunks_mut::<4>();
    let (pairs, last) = limbs.as_chunks::<2>();
    let (qv, vv, r32) = (vdupq_n_s32(p.q), vdupq_n_s32(p.v), vdupq_n_s32(p.r32));
    // `x * s` is `x` or `-x`.
    let s = vdupq_n_s32(if sub { -1 } else { 1 });
    for (dst, src) in full.iter_mut().zip(pairs) {
        // SAFETY: two limbs hold four `u32` halves, and the output chunk holds four lanes.
        unsafe {
            let d = dst.as_mut_ptr();
            let x = vmulq_s32(reduce(lift4(src.as_ptr().cast(), 0, r32), qv, vv), s);
            vst1q_s32(d, reduce(vaddq_s32(vld1q_s32(d), x), qv, vv));
        }
    }
    if let ([_, _], [_]) = (&*rest, last) {
        portable::load_add(rest, last, p, sub);
    }
}

#[target_feature(enable = "neon")]
fn fold_sub_neon(dst: &mut [i32], src: &[i32], start: usize, neg: bool, p: Prime) {
    let d = dst.len();
    assert!(d.is_multiple_of(4) && src.len().is_multiple_of(4) && start.is_multiple_of(4));
    let (qv, vv) = (vdupq_n_s32(p.q), vdupq_n_s32(p.v));
    let (mut pos, mut src) = (start, src);
    while !src.is_empty() {
        let at = pos % d;
        let (run, rest) = src.split_at((d - at).min(src.len()));
        let s = vdupq_n_s32(if neg && (pos / d) % 2 == 1 { -1 } else { 1 });
        let x = dst[at..at + run.len()].as_mut_ptr();
        for i in (0..run.len()).step_by(4) {
            // SAFETY: `i + 4 <= run.len()`, within `run` and `dst[at..]`: lengths are
            // multiples of 4.
            unsafe {
                let y = vmulq_s32(vld1q_s32(run.as_ptr().add(i)), s);
                vst1q_s32(x.add(i), reduce(vsubq_s32(vld1q_s32(x.add(i)), y), qv, vv));
            }
        }
        (pos, src) = (pos + run.len(), rest);
    }
}

#[target_feature(enable = "neon")]
fn halves_neon(lo: &mut [i32], hi: &mut [i32], p: Prime) {
    let n = lo.len();
    assert!(n == hi.len() && n.is_multiple_of(4));
    let qv = vdupq_n_s32(p.q);
    let (h, hq) = portable::half(p);
    let (h, hq) = (vdupq_n_s32(h), vdupq_n_s32(hq));
    for i in (0..n).step_by(4) {
        // SAFETY: `i + 4 <= n`, within `lo` and `hi`.
        unsafe {
            let (pl, ph) = (lo.as_mut_ptr().add(i), hi.as_mut_ptr().add(i));
            let (x, y) = (vld1q_s32(pl), vld1q_s32(ph));
            vst1q_s32(pl, mont(vaddq_s32(y, x), h, hq, qv));
            vst1q_s32(ph, mont(vsubq_s32(y, x), h, hq, qv));
        }
    }
}

#[target_feature(enable = "neon")]
fn pair_neon(r: &mut [i32], m: usize, p: Prime) {
    let n = r.len() - m;
    assert!(n < m && n.is_multiple_of(4) && m.is_multiple_of(n));
    let (qv, vv) = (vdupq_n_s32(p.q), vdupq_n_s32(p.v));
    let r = r.as_mut_ptr();
    for b in (n..m).step_by(n) {
        for i in (0..n).step_by(4) {
            // SAFETY: `b + i + 4 <= m` and `m + i + 4 <= m + n`, within `r`.
            unsafe {
                let x = vld1q_s32(r.add(b + i));
                let ps = r.add(m + i);
                vst1q_s32(ps, reduce(vsubq_s32(vld1q_s32(ps), x), qv, vv));
            }
        }
    }
    let (h, hq) = portable::half(p);
    let (h, hq) = (vdupq_n_s32(h), vdupq_n_s32(hq));
    for i in (0..n).step_by(4) {
        // SAFETY: `i + 4 <= n` and `m + i + 4 <= m + n`, within `r`.
        unsafe {
            let (plo, phi) = (r.add(i), r.add(m + i));
            let x = vld1q_s32(plo);
            let s = vld1q_s32(phi);
            vst1q_s32(plo, mont(vaddq_s32(s, x), h, hq, qv));
            vst1q_s32(phi, mont(vsubq_s32(s, x), h, hq, qv));
        }
    }
}

impl Kernels {
    pub fn neon() -> Self {
        Kernels {
            load: self::load,
            forward: self::forward,
            forward_nega: self::forward_nega,
            inverse: self::inverse,
            inverse_nega: self::inverse_nega,
            pointwise: self::pointwise,
            square: self::square,
            garner: self::garner,
            load_add: self::load_add,
            fold_sub: self::fold_sub,
            halves: self::halves,
            pair: self::pair,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntt::tables::tests::samples;
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    /// `inverse_stage` checks its contract in every build, not only with debug assertions:
    /// here `a` needs more twiddles than `zeta` provides.
    #[test]
    #[should_panic(expected = "base + blocks <= zeta.len()")]
    fn inverse_stage_checks_its_contract() {
        // SAFETY: NEON is enabled for this build.
        unsafe { inverse_stage::<true>(&mut [0; 16], 4, 2, PRIMES[0], &[0; 3]) }
    }

    #[test]
    fn garner_two_matches_scalar() {
        let [p1, p2, _] = PRIMES;
        let edges = |q: i32| [1 - q, -q / 2 - 1, -q / 2, -1, 0, 1, q / 2, q - 1];
        let (mut r1, mut r2) = (Vec::new(), Vec::new());
        for a in edges(p1.q) {
            for b in edges(p2.q) {
                r1.push(a);
                r2.push(b);
            }
        }
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5806);
        r1.extend_from_slice(&samples(&mut rng, p1.q, 4096)[..4096]);
        r2.extend_from_slice(&samples(&mut rng, p2.q, 4096)[..4096]);
        let (mut want1, mut want2) = (r1.clone(), r2.clone());
        for (a, b) in want1.iter_mut().zip(&mut want2) {
            *a = p1.normalize(*a);
            // Compare with the original scalar expression, including its reduction.
            *b = p2.normalize(p2.mont(p2.reduce(*b - *a), GARNER.c12, GARNER.c12q));
        }
        for offset in 0..4 {
            let n = r1.len();
            let (mut a, mut b) = (vec![i32::MAX; n + 8], vec![i32::MAX; n + 8]);
            a[offset..offset + n].copy_from_slice(&r1);
            b[offset..offset + n].copy_from_slice(&r2);
            garner_two(&mut a[offset..offset + n], &mut b[offset..offset + n]);
            assert_eq!(a[offset..offset + n], want1, "r1, offset {offset}");
            assert_eq!(b[offset..offset + n], want2, "v2, offset {offset}");
            for x in [&a, &b] {
                assert!(
                    x[..offset]
                        .iter()
                        .chain(&x[offset + n..])
                        .all(|&v| v == i32::MAX)
                );
            }
        }
        garner_two(&mut [], &mut []);
    }

    #[test]
    fn garner_two_reconstructs_coefficients() {
        let [p1, p2, _] = PRIMES;
        let modulus = p1.q as u64 * p2.q as u64;
        let mut coefficients = vec![
            0,
            1,
            p1.q as u64,
            p2.q as u64,
            modulus / 2,
            modulus - 2,
            modulus - 1,
            0,
        ];
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5807);
        coefficients.extend((0..4096).map(|_| rng.next_u64() % modulus));
        let residues = |p: Prime, parity: usize| -> Vec<i32> {
            coefficients
                .iter()
                .enumerate()
                .map(|(i, &c)| {
                    let r = (c % p.q as u64) as i32;
                    if r != 0 && i % 2 == parity {
                        r - p.q
                    } else {
                        r
                    }
                })
                .collect()
        };
        let (mut r1, mut v2) = (residues(p1, 0), residues(p2, 1));
        garner_two(&mut r1, &mut v2);
        for ((&a, &b), &coefficient) in r1.iter().zip(&v2).zip(&coefficients) {
            assert!((0..p1.q).contains(&a));
            assert!((0..p2.q).contains(&b));
            assert_eq!(a as u64 + p1.q as u64 * b as u64, coefficient);
        }
    }

    #[test]
    #[should_panic(expected = "n == r2.len() && n.is_multiple_of(4)")]
    fn garner_two_rejects_unequal_lengths() {
        garner_two(&mut [0; 4], &mut [0; 8]);
    }

    #[test]
    #[should_panic(expected = "n == r2.len() && n.is_multiple_of(4)")]
    fn garner_two_rejects_partial_vectors() {
        garner_two(&mut [0; 3], &mut [0; 3]);
    }

    /// Each kernel gives exactly what the portable one gives.
    #[test]
    fn matches_portable() {
        crate::ntt::tests::check_kernels_match_portable(&Kernels::neon());
    }

    /// Chunk twiddle materialization matches `Twiddles::get` through `MAX_LOG = 23`,
    /// including `g >= 1024` where `m == 16` takes the factored path.
    #[test]
    fn fill_chunk_twiddles_matches_get_at_max_log() {
        use crate::ntt::tables::{MAX_LOG, Tables};
        let tables = Tables::new(MAX_LOG);
        let max_g = (1usize << (MAX_LOG - L1_BLOCK.trailing_zeros())) - 1;
        for (p, tw) in PRIMES.into_iter().zip(&tables.tw) {
            for g in [8, 512, 1024, max_g] {
                let mut local = [i32::MIN; L1_BLOCK];
                // SAFETY: NEON is enabled for this build and `g <= max_g`.
                unsafe { fill_chunk_twiddles(&mut local, tw, g, p) };
                let mut s = 0u32;
                let mut m = 1usize;
                while m < L1_BLOCK {
                    let base = g << s;
                    for b in 0..m {
                        assert_eq!(local[m + b], tw.get(base + b, p), "g {g}, m {m}, b {b}");
                    }
                    s += 1;
                    m *= 2;
                }
            }
        }
    }
}
