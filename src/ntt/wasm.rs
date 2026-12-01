//! The transform kernels with Wasm SIMD128, four `i32` lanes per vector.
//!
//! Each computes exactly what its `portable.rs` counterpart computes, bit for bit. Wasm
//! has no 32-bit high multiply, so the products are widened with `extmul` (`smull` on
//! `AArch64` hosts) and the wanted halves picked by one shuffle. The `h = 2` and `h = 1`
//! stages run inside registers.

use core::arch::wasm32::*;

use super::Kernels;
use super::crt::GARNER;
use super::portable::{self, L1_BLOCK, inv_idx, reduces_x};
use super::tables::{PRIMES, Prime, S, Twiddles};

/// The high halves of the four signed products `a[i] b[i]`, given as two `i64x2`.
#[inline(always)]
fn high(lo: v128, hi: v128) -> v128 {
    i32x4_shuffle::<1, 3, 5, 7>(lo, hi)
}

/// [`Prime::mont`]: `a w - m q` is a multiple of `2^32` and fits `i64`, so its high
/// half is the result.
#[inline(always)]
fn mont(a: v128, w: v128, wq: v128, q: v128) -> v128 {
    let m = i32x4_mul(a, wq);
    let lo = i64x2_sub(i64x2_extmul_low_i32x4(a, w), i64x2_extmul_low_i32x4(m, q));
    let hi = i64x2_sub(i64x2_extmul_high_i32x4(a, w), i64x2_extmul_high_i32x4(m, q));
    high(lo, hi)
}

/// [`Prime::reduce`]. With `P = x v`, it takes `t = (floor(P / 2^31) + 2^(S-1)) >> S`;
/// both that and `(floor(P / 2^32) + 2^(S-2)) >> (S-1)` are `floor((P + 2^(S+30)) /
/// 2^(S+31))`, and the second needs only the high halves.
#[inline(always)]
fn reduce(x: v128, q: v128, v: v128) -> v128 {
    let p = high(i64x2_extmul_low_i32x4(x, v), i64x2_extmul_high_i32x4(x, v));
    let t = i32x4_shr(i32x4_add(p, i32x4_splat(1 << (S - 2))), (S - 1) as u32);
    i32x4_sub(x, i32x4_mul(t, q))
}

/// [`Prime::normalize`].
#[inline(always)]
fn normalize(x: v128, q: v128) -> v128 {
    i32x4_add(x, v128_and(i32x4_shr(x, 31), q))
}

/// [`Prime::balance`] for values in `(-q, q)`.
#[inline(always)]
fn balance(x: v128, q: v128, h: v128, neg_h: v128) -> v128 {
    let gt = i32x4_gt(x, h);
    let lt = i32x4_lt(x, neg_h);
    let x = i32x4_sub(x, v128_and(gt, q));
    i32x4_add(x, v128_and(lt, q))
}

/// Materializes chunk-local twiddles `local[(1 << s) + b] = zeta[(g << s) + b]` into
/// `local[1..L1_BLOCK]` for chunk base `g >= 1`.
#[inline(always)]
fn fill_chunk_twiddles(local: &mut [i32; L1_BLOCK], tw: &Twiddles, g: usize, p: Prime) {
    let lo = tw.lo();
    let (qv, _, _) = consts(p);
    let (hv, neg_hv) = (i32x4_splat(p.q / 2), i32x4_splat(-(p.q / 2)));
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
            let (fv, fqv) = (i32x4_splat(f), i32x4_splat(fq));
            let bc = [qv, fv];
            let sp = lo.as_ptr();
            let dp = dst.as_mut_ptr();
            for i in (0..m).step_by(4) {
                let [qv, fv] = fresh(&bc);
                // SAFETY: `m` is a power of two >= 16 and `m <= lo.len()`, so `i + 4 <= m`.
                unsafe {
                    let w = ld(sp.add(i));
                    st(dp.add(i), balance(mont(w, fv, fqv, qv), qv, hv, neg_hv));
                }
            }
        }
        s += 1;
        m *= 2;
    }
}

/// `portable::lift` of four 32-bit coefficients.
#[inline(always)]
fn lift(x: v128, r32: v128) -> v128 {
    i32x4_add(x, v128_and(i32x4_shr(x, 31), r32))
}

/// Four `i32` at `p`.
///
/// # Safety
///
/// `p` must have four readable `i32`s.
#[inline(always)]
unsafe fn ld<T>(p: *const T) -> v128 {
    // SAFETY: the caller's contract; Wasm loads need no alignment.
    unsafe { v128_load(p.cast()) }
}

/// Stores four `i32` at `p`.
///
/// # Safety
///
/// `p` must have four writable `i32`s.
#[inline(always)]
unsafe fn st(p: *mut i32, x: v128) {
    // SAFETY: the caller's contract.
    unsafe { v128_store(p.cast(), x) }
}

/// `c`, read from memory. Loops call this for the splats that `extmul` multiplies:
/// LLVM otherwise hoists their sign extension out of the loop, and the product becomes
/// an `i64x2.mul`, which V8 expands to about seven instructions on `AArch64`.
#[inline(always)]
fn fresh<const N: usize>(c: &[v128; N]) -> [v128; N] {
    *core::hint::black_box(c)
}

/// The constants of `p`: `q`, `v` and `q^-1`.
#[inline(always)]
fn consts(p: Prime) -> (v128, v128, v128) {
    (i32x4_splat(p.q), i32x4_splat(p.v), i32x4_splat(p.qinv))
}

pub(crate) fn load(dst: &mut [i32], limbs: &[u64], p: Prime) {
    let m = 2 * limbs.len();
    assert!(dst.len() >= m);
    let full = m / 4 * 4;
    let (qv, vv, _) = consts(p);
    let (r32, c) = (i32x4_splat(p.r32), [vv]);
    let src = limbs.as_ptr().cast::<u32>();
    for i in (0..full).step_by(4) {
        let [vv] = fresh(&c);
        // SAFETY: `i + 4 <= full <= m`: the `u32` halves of `limbs` (little-endian, so
        // low half first) and the start of `dst`.
        unsafe {
            st(
                dst.as_mut_ptr().add(i),
                reduce(lift(ld(src.add(i)), r32), qv, vv),
            )
        }
    }
    if full < m {
        let l = limbs[limbs.len() - 1];
        dst[full] = portable::load_one(l as u32, p);
        dst[full + 1] = portable::load_one((l >> 32) as u32, p);
    }
    dst[m..].fill(0);
}

pub(crate) fn forward(a: &mut [i32], p: Prime, tw: &Twiddles) {
    forward_core::<false>(a, p, tw);
}

pub(crate) fn forward_nega(a: &mut [i32], p: Prime, tw: &Twiddles) {
    forward_core::<true>(a, p, tw);
}

#[inline(always)]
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
    if reduces_x(cstage) {
        forward_last2::<ALL_TWIDDLES, true>(chunk, cbase, p, zeta);
    } else {
        forward_last2::<ALL_TWIDDLES, false>(chunk, cbase, p, zeta);
    }
}

fn forward_core<const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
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

#[inline(always)]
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

#[inline(always)]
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
    let (qv, vv, _) = consts(p);
    let c = [qv, vv];
    let ptr = a.as_mut_ptr();
    let start = if !ALL_TWIDDLES {
        for j in (0..h).step_by(4) {
            let [_, vv] = fresh(&c);
            // SAFETY: `j + h + 4 <= 2 * h <= n`.
            unsafe {
                let (px, py) = (ptr.add(j), ptr.add(j + h));
                let (mut x, mut y) = (ld(px), ld(py));
                if RX {
                    x = reduce(x, qv, vv);
                    y = reduce(y, qv, vv);
                }
                st(px, i32x4_add(x, y));
                st(py, i32x4_sub(x, y));
            }
        }
        1
    } else {
        0
    };
    for b in start..blocks {
        let w_scalar = zeta[base + b];
        let w = i32x4_splat(w_scalar);
        let wq = i32x4_splat(p.wq(w_scalar));
        let bc = [qv, vv, w];
        let s = b * (2 * h);
        for j in (0..h).step_by(4) {
            let [qv, vv, w] = fresh(&bc);
            // SAFETY: `s + j + h + 4 <= n`.
            unsafe {
                let (px, py) = (ptr.add(s + j), ptr.add(s + j + h));
                let x = ld(px);
                let x = if RX { reduce(x, qv, vv) } else { x };
                let t = mont(ld(py), w, wq, qv);
                st(px, i32x4_add(x, t));
                st(py, i32x4_sub(x, t));
            }
        }
    }
}

#[inline(always)]
fn forward_last2<const ALL_TWIDDLES: bool, const RX2: bool>(
    a: &mut [i32],
    base2: usize,
    p: Prime,
    zeta: &[i32],
) {
    let n = a.len();
    assert!(n.is_multiple_of(8) && 2 * base2 + n / 2 <= zeta.len());
    let (qv, vv, qinv) = consts(p);
    let c = [qv, vv];
    let ptr = a.as_mut_ptr();
    let base1 = 2 * base2;
    let start_i = if !ALL_TWIDDLES {
        let [qv, vv] = fresh(&c);
        // SAFETY: `n >= 8`, `zeta.len() >= 4`.
        unsafe {
            let (v0, v1) = (ld(ptr), ld(ptr.add(4)));
            let (x, y) = (i64x2_shuffle::<0, 2>(v0, v1), i64x2_shuffle::<1, 3>(v0, v1));
            let x0 = if RX2 { reduce(x, qv, vv) } else { x };
            let y_red = if RX2 { reduce(y, qv, vv) } else { y };
            let w2 = i32x4_splat(zeta[1]);
            let y_mul = mont(y, w2, i32x4_mul(w2, qinv), qv);
            let t = i64x2_shuffle::<0, 3>(y_red, y_mul);
            let (x, y) = (i32x4_add(x0, t), i32x4_sub(x0, t));
            let (v0, v1) = (i64x2_shuffle::<0, 2>(x, y), i64x2_shuffle::<1, 3>(x, y));
            let (x, y) = (
                i32x4_shuffle::<0, 2, 4, 6>(v0, v1),
                i32x4_shuffle::<1, 3, 5, 7>(v0, v1),
            );
            let x0 = if !RX2 { reduce(x, qv, vv) } else { x };
            let y_red = if !RX2 { reduce(y, qv, vv) } else { y };
            let w1 = ld(zeta.as_ptr());
            let y_mul = mont(y, w1, i32x4_mul(w1, qinv), qv);
            let t = i32x4_shuffle::<0, 5, 6, 7>(y_red, y_mul);
            let (s, d) = (
                reduce(i32x4_add(x0, t), qv, vv),
                reduce(i32x4_sub(x0, t), qv, vv),
            );
            st(ptr, i32x4_shuffle::<0, 4, 1, 5>(s, d));
            st(ptr.add(4), i32x4_shuffle::<2, 6, 3, 7>(s, d));
        }
        8
    } else {
        0
    };
    let zptr = zeta.as_ptr();
    for i in (start_i..n).step_by(8) {
        let [qv, vv] = fresh(&c);
        let b2 = base2 + i / 4;
        let b1 = base1 + i / 2;
        // SAFETY: `i + 8 <= n`, `b2 + 2 <= zeta.len()`, `b1 + 4 <= zeta.len()`.
        unsafe {
            let (v0, v1) = (ld(ptr.add(i)), ld(ptr.add(i + 4)));
            let (x, y) = (i64x2_shuffle::<0, 2>(v0, v1), i64x2_shuffle::<1, 3>(v0, v1));
            let w2 = i32x4(zeta[b2], zeta[b2], zeta[b2 + 1], zeta[b2 + 1]);
            let x0 = if RX2 { reduce(x, qv, vv) } else { x };
            let t = mont(y, w2, i32x4_mul(w2, qinv), qv);
            let (x, y) = (i32x4_add(x0, t), i32x4_sub(x0, t));
            let (v0, v1) = (i64x2_shuffle::<0, 2>(x, y), i64x2_shuffle::<1, 3>(x, y));
            let (x, y) = (
                i32x4_shuffle::<0, 2, 4, 6>(v0, v1),
                i32x4_shuffle::<1, 3, 5, 7>(v0, v1),
            );
            let w1 = ld(zptr.add(b1));
            let x0 = if !RX2 { reduce(x, qv, vv) } else { x };
            let t = mont(y, w1, i32x4_mul(w1, qinv), qv);
            let (s, d) = (
                reduce(i32x4_add(x0, t), qv, vv),
                reduce(i32x4_sub(x0, t), qv, vv),
            );
            st(ptr.add(i), i32x4_shuffle::<0, 4, 1, 5>(s, d));
            st(ptr.add(i + 4), i32x4_shuffle::<2, 6, 3, 7>(s, d));
        }
    }
}

pub(crate) fn inverse(a: &mut [i32], p: Prime, tw: &Twiddles) {
    inverse_core::<false>(a, p, tw);
}

pub(crate) fn inverse_nega(a: &mut [i32], p: Prime, tw: &Twiddles) {
    inverse_core::<true>(a, p, tw);
}

#[inline(always)]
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

fn inverse_core<const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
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

#[inline(always)]
fn inverse_first2<const ALL_TWIDDLES: bool>(
    a: &mut [i32],
    base1: usize,
    base2: usize,
    p: Prime,
    zeta: &[i32],
) {
    let n = a.len();
    assert!(n.is_multiple_of(8) && base1 + n / 2 <= zeta.len());
    let (qv, vv, qinv) = consts(p);
    let c = [qv, vv];
    let ptr = a.as_mut_ptr();
    let start_i = if !ALL_TWIDDLES {
        let [qv, vv] = fresh(&c);
        // SAFETY: `n >= 8`, `zeta.len() >= 4`.
        unsafe {
            let (v0, v1) = (ld(ptr), ld(ptr.add(4)));
            let (u, v) = (
                i32x4_shuffle::<0, 2, 4, 6>(v0, v1),
                i32x4_shuffle::<1, 3, 5, 7>(v0, v1),
            );
            let sum = reduce(i32x4_add(u, v), qv, vv);
            let dif0 = reduce(i32x4_sub(u, v), qv, vv);
            let w1 = i32x4(0, zeta[1], zeta[3], zeta[2]);
            let dif_mul = mont(i32x4_sub(v, u), w1, i32x4_mul(w1, qinv), qv);
            let dif = i32x4_shuffle::<0, 5, 6, 7>(dif0, dif_mul);
            let (v0, v1) = (
                i32x4_shuffle::<0, 4, 1, 5>(sum, dif),
                i32x4_shuffle::<2, 6, 3, 7>(sum, dif),
            );
            let (u, v) = (i64x2_shuffle::<0, 2>(v0, v1), i64x2_shuffle::<1, 3>(v0, v1));
            let sum = reduce(i32x4_add(u, v), qv, vv);
            let dif0 = reduce(i32x4_sub(u, v), qv, vv);
            let w2 = i32x4_splat(zeta[1]);
            let dif_mul = mont(i32x4_sub(v, u), w2, i32x4_mul(w2, qinv), qv);
            let dif = i64x2_shuffle::<0, 3>(dif0, dif_mul);
            st(ptr, i64x2_shuffle::<0, 2>(sum, dif));
            st(ptr.add(4), i64x2_shuffle::<1, 3>(sum, dif));
        }
        8
    } else {
        0
    };
    let zptr = zeta.as_ptr();
    for i in (start_i..n).step_by(8) {
        let [qv, vv] = fresh(&c);
        let b1 = base1 + i / 2;
        let b2 = base2 + i / 4;
        let idx1 = inv_idx(b1 + 3);
        let idx2 = inv_idx(b2 + 1);
        // SAFETY: `i + 8 <= n`, `idx1 + 4 <= zeta.len()`, `idx2 + 2 <= zeta.len()`.
        unsafe {
            let (v0, v1) = (ld(ptr.add(i)), ld(ptr.add(i + 4)));
            let (u, v) = (
                i32x4_shuffle::<0, 2, 4, 6>(v0, v1),
                i32x4_shuffle::<1, 3, 5, 7>(v0, v1),
            );
            let w1_raw = ld(zptr.add(idx1));
            let w1 = i32x4_shuffle::<3, 2, 1, 0>(w1_raw, w1_raw);
            let sum = reduce(i32x4_add(u, v), qv, vv);
            let dif = mont(i32x4_sub(v, u), w1, i32x4_mul(w1, qinv), qv);
            let (v0, v1) = (
                i32x4_shuffle::<0, 4, 1, 5>(sum, dif),
                i32x4_shuffle::<2, 6, 3, 7>(sum, dif),
            );
            let (u, v) = (i64x2_shuffle::<0, 2>(v0, v1), i64x2_shuffle::<1, 3>(v0, v1));
            let w2 = i32x4(zeta[idx2 + 1], zeta[idx2 + 1], zeta[idx2], zeta[idx2]);
            let sum = reduce(i32x4_add(u, v), qv, vv);
            let dif = mont(i32x4_sub(v, u), w2, i32x4_mul(w2, qinv), qv);
            st(ptr.add(i), i64x2_shuffle::<0, 2>(sum, dif));
            st(ptr.add(i + 4), i64x2_shuffle::<1, 3>(sum, dif));
        }
    }
}

#[inline(always)]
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
    let (qv, vv, _) = consts(p);
    let c = [qv, vv];
    let ptr = a.as_mut_ptr();
    let start = if !ALL_TWIDDLES {
        for j in (0..h).step_by(4) {
            let [_, vv] = fresh(&c);
            // SAFETY: `j + h + 4 <= 2 * h <= n`.
            unsafe {
                let (px, py) = (ptr.add(j), ptr.add(j + h));
                let (u, v) = (ld(px), ld(py));
                st(px, reduce(i32x4_add(u, v), qv, vv));
                st(py, reduce(i32x4_sub(u, v), qv, vv));
            }
        }
        1
    } else {
        0
    };
    for b in start..blocks {
        let w_scalar = zeta[inv_idx(base + b)];
        let w = i32x4_splat(w_scalar);
        let wq = i32x4_splat(p.wq(w_scalar));
        let bc = [qv, vv, w];
        let s = b * (2 * h);
        for j in (0..h).step_by(4) {
            let [qv, vv, w] = fresh(&bc);
            // SAFETY: `s + j + h + 4 <= n`.
            unsafe {
                let (px, py) = (ptr.add(s + j), ptr.add(s + j + h));
                let (u, v) = (ld(px), ld(py));
                st(px, reduce(i32x4_add(u, v), qv, vv));
                st(py, mont(i32x4_sub(v, u), w, wq, qv));
            }
        }
    }
}

pub(crate) fn pointwise(a: &mut [i32], b: &[i32], p: Prime) {
    let n = a.len();
    assert!(n == b.len() && n.is_multiple_of(4));
    let (k, kq) = p.scale(n);
    let (qv, _, qinv) = consts(p);
    let (k, kq) = (i32x4_splat(k), i32x4_splat(kq));
    let c = [qv, k];
    for i in (0..n).step_by(4) {
        let [qv, k] = fresh(&c);
        // SAFETY: `i + 4 <= n` for both slices.
        unsafe {
            let x = ld(a.as_ptr().add(i));
            let y = ld(b.as_ptr().add(i));
            let c = mont(x, y, i32x4_mul(y, qinv), qv);
            st(a.as_mut_ptr().add(i), mont(c, k, kq, qv));
        }
    }
}

pub(crate) fn square(a: &mut [i32], p: Prime) {
    let n = a.len();
    assert!(n.is_multiple_of(4));
    let (k, kq) = p.scale(n);
    let (qv, _, qinv) = consts(p);
    let (k, kq) = (i32x4_splat(k), i32x4_splat(kq));
    let c = [qv, k];
    for i in (0..n).step_by(4) {
        let [qv, k] = fresh(&c);
        // SAFETY: `i + 4 <= n`.
        unsafe {
            let x = ld(a.as_ptr().add(i));
            let c = mont(x, x, i32x4_mul(x, qinv), qv);
            st(a.as_mut_ptr().add(i), mont(c, k, kq, qv));
        }
    }
}

pub(crate) fn garner([r1, r2, r3]: [&mut [i32]; 3]) {
    let n = r1.len();
    assert!(n == r2.len() && n == r3.len() && n.is_multiple_of(4));
    let [p1, p2, p3] = PRIMES;
    let (q1, q2, q3) = (i32x4_splat(p1.q), i32x4_splat(p2.q), i32x4_splat(p3.q));
    let g = GARNER;
    let (c12, c12q) = (i32x4_splat(g.c12), i32x4_splat(g.c12q));
    let (c13, c13q) = (i32x4_splat(g.c13), i32x4_splat(g.c13q));
    let (c23, c23q) = (i32x4_splat(g.c23), i32x4_splat(g.c23q));
    let k = [q2, q3, c12, c13, c23];
    for i in (0..n).step_by(4) {
        let [q2, q3, c12, c13, c23] = fresh(&k);
        // SAFETY: `i + 4 <= n` for all three slices.
        unsafe {
            // Only `a` is normalized, as in `portable::garner`.
            let a = normalize(ld(r1.as_ptr().add(i)), q1);
            let (b, c) = (ld(r2.as_ptr().add(i)), ld(r3.as_ptr().add(i)));
            let v2 = normalize(mont(i32x4_sub(b, a), c12, c12q, q2), q2);
            let t = mont(i32x4_sub(c, a), c13, c13q, q3);
            let v3 = normalize(mont(i32x4_sub(t, v2), c23, c23q, q3), q3);
            st(r1.as_mut_ptr().add(i), a);
            st(r2.as_mut_ptr().add(i), v2);
            st(r3.as_mut_ptr().add(i), v3);
        }
    }
}

/// `radix::garner_two_portable` for lengths divisible by four.
pub(super) fn garner_two(r1: &mut [i32], r2: &mut [i32]) {
    let n = r1.len();
    assert!(n == r2.len() && n.is_multiple_of(4));
    let [p1, p2, _] = PRIMES;
    let (q1, q2) = (i32x4_splat(p1.q), i32x4_splat(p2.q));
    let c12q = i32x4_splat(GARNER.c12q);
    let k = [q2, i32x4_splat(GARNER.c12)];
    for i in (0..n).step_by(4) {
        let [q2, c12] = fresh(&k);
        // SAFETY: `i + 4 <= n` for both slices.
        unsafe {
            let a = normalize(ld(r1.as_ptr().add(i)), q1);
            let b = ld(r2.as_ptr().add(i));
            let v2 = normalize(mont(i32x4_sub(b, a), c12, c12q, q2), q2);
            st(r1.as_mut_ptr().add(i), a);
            st(r2.as_mut_ptr().add(i), v2);
        }
    }
}

pub(crate) fn load_add(dst: &mut [i32], limbs: &[u64], p: Prime, sub: bool) {
    let m = 2 * limbs.len();
    assert!(dst.len() >= m);
    let full = m / 4 * 4;
    let (qv, vv, _) = consts(p);
    let r32 = i32x4_splat(p.r32);
    // `x * s` is `x` or `-x`.
    let s = i32x4_splat(if sub { -1 } else { 1 });
    let c = [vv];
    let src = limbs.as_ptr().cast::<u32>();
    for i in (0..full).step_by(4) {
        let [vv] = fresh(&c);
        // SAFETY: `i + 4 <= full <= m`, within the halves of `limbs` and `dst`.
        unsafe {
            let d = dst.as_mut_ptr().add(i);
            let x = i32x4_mul(reduce(lift(ld(src.add(i)), r32), qv, vv), s);
            st(d, reduce(i32x4_add(ld(d), x), qv, vv));
        }
    }
    if full < m {
        portable::load_add(&mut dst[full..m], &limbs[limbs.len() - 1..], p, sub);
    }
}

pub(crate) fn fold_sub(dst: &mut [i32], src: &[i32], start: usize, neg: bool, p: Prime) {
    let d = dst.len();
    assert!(d.is_multiple_of(4) && src.len().is_multiple_of(4) && start.is_multiple_of(4));
    let (qv, vv, _) = consts(p);
    let c = [vv];
    let (mut pos, mut src) = (start, src);
    while !src.is_empty() {
        let at = pos % d;
        let (run, rest) = src.split_at((d - at).min(src.len()));
        let s = i32x4_splat(if neg && (pos / d) % 2 == 1 { -1 } else { 1 });
        let x = dst[at..at + run.len()].as_mut_ptr();
        for i in (0..run.len()).step_by(4) {
            let [vv] = fresh(&c);
            // SAFETY: `i + 4 <= run.len()`, within `run` and `dst[at..]`: lengths are
            // multiples of 4.
            unsafe {
                let y = i32x4_mul(ld(run.as_ptr().add(i)), s);
                st(x.add(i), reduce(i32x4_sub(ld(x.add(i)), y), qv, vv));
            }
        }
        (pos, src) = (pos + run.len(), rest);
    }
}

pub(crate) fn halves(lo: &mut [i32], hi: &mut [i32], p: Prime) {
    let n = lo.len();
    assert!(n == hi.len() && n.is_multiple_of(4));
    let qv = i32x4_splat(p.q);
    let (h, hq) = portable::half(p);
    let (h, hq) = (i32x4_splat(h), i32x4_splat(hq));
    let c = [qv, h];
    for i in (0..n).step_by(4) {
        let [qv, h] = fresh(&c);
        // SAFETY: `i + 4 <= n`, within `lo` and `hi`.
        unsafe {
            let (pl, ph) = (lo.as_mut_ptr().add(i), hi.as_mut_ptr().add(i));
            let (x, y) = (ld(pl), ld(ph));
            st(pl, mont(i32x4_add(y, x), h, hq, qv));
            st(ph, mont(i32x4_sub(y, x), h, hq, qv));
        }
    }
}

pub(crate) fn pair(r: &mut [i32], m: usize, p: Prime) {
    let n = r.len() - m;
    assert!(n < m && n.is_multiple_of(4) && m.is_multiple_of(n));
    let (qv, vv, _) = consts(p);
    let c = [vv];
    let r = r.as_mut_ptr();
    for b in (n..m).step_by(n) {
        for i in (0..n).step_by(4) {
            let [vv] = fresh(&c);
            // SAFETY: `b + i + 4 <= m` and `m + i + 4 <= m + n`, within `r`.
            unsafe {
                let x = ld(r.add(b + i));
                let ps = r.add(m + i);
                st(ps, reduce(i32x4_sub(ld(ps), x), qv, vv));
            }
        }
    }
    let (h, hq) = portable::half(p);
    let (h, hq) = (i32x4_splat(h), i32x4_splat(hq));
    let c = [qv, h];
    for i in (0..n).step_by(4) {
        let [qv, h] = fresh(&c);
        // SAFETY: `i + 4 <= n` and `m + i + 4 <= m + n`, within `r`.
        unsafe {
            let (plo, phi) = (r.add(i), r.add(m + i));
            let x = ld(plo);
            let s = ld(phi);
            st(plo, mont(i32x4_add(s, x), h, hq, qv));
            st(phi, mont(i32x4_sub(s, x), h, hq, qv));
        }
    }
}

impl Kernels {
    pub fn wasm() -> Self {
        Kernels {
            load,
            forward,
            forward_nega,
            inverse,
            inverse_nega,
            pointwise,
            square,
            garner,
            load_add,
            fold_sub,
            halves,
            pair,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntt::tables::tests::samples;
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::SeedableRng;

    /// `mont` and `reduce` on edge and random lanes against the scalar ones.
    #[test]
    fn arithmetic_matches_scalar() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(41);
        for p in PRIMES {
            let (qv, vv, qinv) = consts(p);
            let wide = samples(&mut rng, i32::MAX, 4000);
            let wide = [&[i32::MIN, i32::MIN + 1][..], &wide].concat();
            let w = samples(&mut rng, p.q / 2 + 1, 4000);
            for (x, w) in wide
                .as_chunks::<4>()
                .0
                .iter()
                .zip(w.as_chunks::<4>().0.iter().cycle())
            {
                let (xv, wv) = (i32x4(x[0], x[1], x[2], x[3]), i32x4(w[0], w[1], w[2], w[3]));
                let got = reduce(xv, qv, vv);
                let m = mont(xv, wv, i32x4_mul(wv, qinv), qv);
                for l in 0..4 {
                    let lane = |v: v128| -> i32 {
                        let mut a = [0i32; 4];
                        // SAFETY: `a` has four `i32`s.
                        unsafe { st(a.as_mut_ptr(), v) };
                        a[l]
                    };
                    assert_eq!(lane(got), p.reduce(x[l]), "reduce {}", x[l]);
                    assert_eq!(lane(m), p.mont(x[l], w[l], p.wq(w[l])), "mont {}", x[l]);
                }
            }
        }
    }

    /// Each kernel gives exactly what the portable one gives.
    #[test]
    fn matches_portable() {
        crate::ntt::tests::check_kernels_match_portable(&Kernels::wasm());
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(42);
        let n = 4096;
        let r1 = samples(&mut rng, PRIMES[0].q, n)[..n].to_vec();
        let r2 = samples(&mut rng, PRIMES[1].q, n)[..n].to_vec();
        let ((mut a1, mut a2), (mut b1, mut b2)) = ((r1.clone(), r2.clone()), (r1, r2));
        garner_two(&mut a1, &mut a2);
        crate::ntt::radix::garner_two_portable(&mut b1, &mut b2);
        assert_eq!((a1, a2), (b1, b2), "garner_two");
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
                fill_chunk_twiddles(&mut local, tw, g, p);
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
