//! Full plain-Rust kernels, also used as comparisons and by x86 wrappers.

use super::super::crt::GARNER;
use super::super::tables::{PRIMES, Prime, Twiddles};
use super::super::{Kernels, portable};
use super::{L1_BLOCK, half, inv_idx, load_one, reduces_x};

#[inline(always)]
pub(crate) fn load(dst: &mut [i32], limbs: &[u64], p: Prime) {
    let (head, rest) = dst.split_at_mut(2 * limbs.len());
    for (d, &l) in head.as_chunks_mut::<2>().0.iter_mut().zip(limbs) {
        *d = [load_one(l as u32, p), load_one((l >> 32) as u32, p)];
    }
    rest.fill(0);
}

/// Materializes all `L1_BLOCK - 1` chunk-local twiddles for chunk base `g >= 1` into
/// `local[1..L1_BLOCK]` so that `local[(1 << s) + b] == zeta[(g << s) + b]` for
/// `0 <= s < log2(L1_BLOCK)` and `0 <= b < (1 << s)`.
#[inline(always)]
fn fill_chunk_twiddles(local: &mut [i32; L1_BLOCK], tw: &Twiddles, g: usize, p: Prime) {
    let lo = tw.lo();
    let mut s = 0u32;
    let mut m = 1usize;
    while m < L1_BLOCK {
        let base = g << s;
        let dst = &mut local[m..2 * m];
        if base + m <= lo.len() {
            dst.copy_from_slice(&lo[base..base + m]);
        } else {
            let f = tw.get(base, p);
            let fq = p.wq(f);
            for (d, &w) in dst.iter_mut().zip(&lo[..m]) {
                *d = p.balance(p.mont(w, f, fq));
            }
        }
        s += 1;
        m *= 2;
    }
}

// The short AVX-512 fallback fits in one chunk. Calling the full
// portable transform here reserves a 16 KiB local twiddle array on
// the vector path, even when it never needs a factored chunk.
#[cfg(any(test, all(target_arch = "x86_64", target_feature = "sse2")))]
pub(crate) fn small_forward<const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
    debug_assert!(a.len().is_power_of_two() && (2..32).contains(&a.len()));
    forward_chunk::<NEGA>(a, a.len() / 2, usize::from(NEGA), 0, p, tw.lo());
}

#[cfg(any(test, all(target_arch = "x86_64", target_feature = "sse2")))]
pub(crate) fn small_inverse<const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
    debug_assert!(a.len().is_power_of_two() && (2..32).contains(&a.len()));
    inverse_chunk::<NEGA>(a, usize::from(NEGA), p, tw.lo());
}

/// Cooley-Tukey cyclic forward transform: natural order in, bit-reversed order out.
/// `a.len()` is a power of two at least 2, with `tw.len() >= a.len() / 2`.
/// Reductions follow [`reduces_x`]. Sub-blocks of at most [`L1_BLOCK`] elements run
/// depth-first to stay in L1 cache.
#[inline(always)]
pub(crate) fn forward(a: &mut [i32], p: Prime, tw: &Twiddles) {
    forward_core::<false>(a, p, tw);
}

/// Cooley-Tukey negacyclic forward transform: natural order in, bit-reversed order out
/// at odd frequencies `w_(2n)^(2*bitrev(j) + 1)`, without a separate twist pass.
/// `a.len()` is a power of two at least 2, with `tw.len() >= a.len()`.
#[inline(always)]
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
    while ch >= 1 {
        let last = ch == 1;
        forward_stage_dispatch::<ALL_TWIDDLES>(chunk, ch, cbase, cstage, last, p, zeta);
        cstage += 1;
        ch /= 2;
        cbase *= 2;
    }
}

#[inline(always)]
fn forward_core<const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
    let n = a.len();
    let need = if NEGA { n } else { n / 2 };
    debug_assert!(n.is_power_of_two() && n >= 2 && tw.len() >= need);
    let lo = tw.lo();
    let mut stage = 0u32;
    let mut h = n / 2;
    let mut base = usize::from(NEGA);
    // Outer stages above L1_BLOCK: breadth-first across the full array.
    // All outer-stage indices stay below `L1_BLOCK / 2 <= lo.len()`.
    while 2 * h > L1_BLOCK {
        forward_stage_dispatch::<NEGA>(a, h, base, stage, false, p, lo);
        stage += 1;
        h /= 2;
        base *= 2;
    }
    // Inner stages (sub-block size <= L1_BLOCK): depth-first per chunk.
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
    last: bool,
    p: Prime,
    zeta: &[i32],
) {
    match (reduces_x(stage), last) {
        (false, false) => forward_stage::<ALL_TWIDDLES, false, false>(a, h, base, p, zeta),
        (true, false) => forward_stage::<ALL_TWIDDLES, true, false>(a, h, base, p, zeta),
        (false, true) => forward_stage::<ALL_TWIDDLES, false, true>(a, h, base, p, zeta),
        (true, true) => forward_stage::<ALL_TWIDDLES, true, true>(a, h, base, p, zeta),
    }
}

/// One CT forward stage on `a` with butterfly distance `h`, using twiddles
/// `zeta[base + b]` for block `b`. When `!ALL_TWIDDLES`, block `0` has `base == 0`
/// (`w = 1`) and skips the Montgomery multiply.
#[inline(always)]
fn forward_stage<const ALL_TWIDDLES: bool, const RX: bool, const LAST: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    p: Prime,
    zeta: &[i32],
) {
    // Input bounds for `reduces_x` (`ntt::proofs` checks each butterfly). The `w = 1`
    // block reduces both inputs to `<= q / 2 + 32` on odd stages, so the following even
    // stage can reach `2 q + 128 < 2^31`.
    let bound = if RX { 2 * p.q + 128 } else { p.q + p.q / 4 };
    let mut iter = a.chunks_exact_mut(2 * h);
    let start = if !ALL_TWIDDLES {
        if let Some(blk) = iter.next() {
            let (x, y) = blk.split_at_mut(h);
            for (x, y) in x.iter_mut().zip(y) {
                debug_assert!((1 - bound..bound).contains(x) && (1 - bound..bound).contains(y));
                let x0 = if RX { p.reduce(*x) } else { *x };
                let t = if RX { p.reduce(*y) } else { *y };
                let (s, d) = (x0 + t, x0 - t);
                (*x, *y) = if LAST {
                    (p.reduce(s), p.reduce(d))
                } else {
                    (s, d)
                };
            }
        }
        1
    } else {
        0
    };
    for (b, blk) in iter.enumerate() {
        let w = zeta[base + start + b];
        let wq = p.wq(w);
        let (x, y) = blk.split_at_mut(h);
        for (x, y) in x.iter_mut().zip(y) {
            debug_assert!((1 - bound..bound).contains(x) && (1 - bound..bound).contains(y));
            let t = p.mont(*y, w, wq);
            let x0 = if RX { p.reduce(*x) } else { *x };
            let (s, d) = (x0 + t, x0 - t);
            (*x, *y) = if LAST {
                (p.reduce(s), p.reduce(d))
            } else {
                (s, d)
            };
        }
    }
}

/// Gentleman-Sande cyclic inverse transform: bit-reversed order in, natural order out,
/// times `a.len()`. `a.len()` is a power of two at least 2, with `tw.len() >= a.len() / 2`.
/// Every stage reduces its sums and uses `mont` for multiplied differences, keeping all
/// values in `(-q, q)`. Sub-blocks of at most [`L1_BLOCK`] elements run depth-first first.
#[inline(always)]
pub(crate) fn inverse(a: &mut [i32], p: Prime, tw: &Twiddles) {
    inverse_core::<false>(a, p, tw);
}

/// Gentleman-Sande negacyclic inverse transform: bit-reversed order in, natural order
/// out, times `a.len()`, without a separate untwist pass. `a.len()` is a power of two at
/// least 2, with `tw.len() >= a.len()`.
#[inline(always)]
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
    let mut h = 1usize;
    let mut shift = (chunk_size / 2).trailing_zeros();
    while h < chunk_size {
        let cbase = top_g << shift;
        inverse_stage::<ALL_TWIDDLES>(chunk, h, cbase, p, zeta);
        h *= 2;
        shift = shift.saturating_sub(1);
    }
}

#[inline(always)]
fn inverse_core<const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
    let n = a.len();
    let need = if NEGA { n } else { n / 2 };
    debug_assert!(n.is_power_of_two() && n >= 2 && tw.len() >= need);
    let lo = tw.lo();
    let chunk_size = n.min(L1_BLOCK);
    let top_blocks = n / chunk_size;
    let top_base = if NEGA { top_blocks } else { 0 };
    // Inner stages (2 * h <= chunk_size): depth-first per chunk.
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
    // Outer stages (2 * h > chunk_size): breadth-first across the full array.
    // All outer-stage indices stay below `L1_BLOCK / 2 <= lo.len()`.
    let mut h = chunk_size;
    let mut blocks = n / (2 * h);
    while h < n {
        let base = if NEGA { blocks } else { 0 };
        inverse_stage::<NEGA>(a, h, base, p, lo);
        h *= 2;
        blocks /= 2;
    }
}

/// One GS inverse stage on `a` with butterfly distance `h` and forward block base `base`.
/// When `!ALL_TWIDDLES`, block `0` has `base == 0` (`w = 1`) and skips the multiply.
#[inline(always)]
fn inverse_stage<const ALL_TWIDDLES: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    p: Prime,
    zeta: &[i32],
) {
    let mut iter = a.chunks_exact_mut(2 * h);
    let start = if !ALL_TWIDDLES {
        if let Some(blk) = iter.next() {
            let (x, y) = blk.split_at_mut(h);
            for (x, y) in x.iter_mut().zip(y) {
                let (u, v) = (*x, *y);
                *x = p.reduce(u + v);
                *y = p.reduce(u - v);
            }
        }
        1
    } else {
        0
    };
    for (b, blk) in iter.enumerate() {
        let w = zeta[inv_idx(base + start + b)];
        let wq = p.wq(w);
        let (x, y) = blk.split_at_mut(h);
        for (x, y) in x.iter_mut().zip(y) {
            let (u, v) = (*x, *y);
            *x = p.reduce(u + v);
            *y = p.mont(v - u, w, wq);
        }
    }
}

#[inline(always)]
pub(crate) fn pointwise(a: &mut [i32], b: &[i32], p: Prime) {
    debug_assert_eq!(a.len(), b.len());
    let (k, kq) = p.scale(a.len());
    for (x, &y) in a.iter_mut().zip(b) {
        *x = p.mont(p.mont(*x, y, p.wq(y)), k, kq);
    }
}

#[inline(always)]
pub(crate) fn square(a: &mut [i32], p: Prime) {
    let (k, kq) = p.scale(a.len());
    for x in a {
        *x = p.mont(p.mont(*x, *x, p.wq(*x)), k, kq);
    }
}

/// Subtracts `x^start src` from `dst`, modulo `x^d + 1` (`neg`) or `x^d - 1`, for
/// `d = dst.len()`: `src[t]` goes to `(start + t) mod d`, negated when `neg` and
/// `(start + t) / d` is odd.
#[inline(always)]
pub(crate) fn fold_sub(dst: &mut [i32], src: &[i32], start: usize, neg: bool, p: Prime) {
    let d = dst.len();
    let (mut pos, mut src) = (start, src);
    while !src.is_empty() {
        let at = pos % d;
        let (run, rest) = src.split_at((d - at).min(src.len()));
        let s = if neg && (pos / d) % 2 == 1 { -1 } else { 1 };
        for (x, &y) in dst[at..].iter_mut().zip(run) {
            // Both are below `q` in magnitude.
            *x = p.reduce(*x - s * y);
        }
        (pos, src) = (pos + run.len(), rest);
    }
}

/// `(lo[i], hi[i]) = ((hi[i] + lo[i]) / 2, (hi[i] - lo[i]) / 2)`.
#[inline(always)]
pub(crate) fn halves(lo: &mut [i32], hi: &mut [i32], p: Prime) {
    debug_assert_eq!(lo.len(), hi.len());
    let (h, hq) = half(p);
    for (lo, hi) in lo.iter_mut().zip(hi) {
        // Both are below `q` in magnitude, so the sum and difference are below 2^31.
        (*lo, *hi) = (p.mont(*hi + *lo, h, hq), p.mont(*hi - *lo, h, hq));
    }
}

/// [`super::super::crt()`] for `r = [c mod (x^m + 1) | c mod (x^n - 1)]`, `n = r.len() - m`.
/// Requires `n < m`; then `n` divides `m`.
///
/// With `c = sum_k C_k x^(kn)` in blocks of `n`, `k <= m / n`, the first residue is
/// `C_0 - C_(m/n)` in block 0 and `C_k` in block `k`, and the second is `sum_k C_k`. So
/// `C_0 + C_(m/n)` is the second minus blocks `1..m/n` of the first, and only blocks 0
/// and `m/n` change.
#[inline(always)]
pub(crate) fn pair(r: &mut [i32], m: usize, p: Prime) {
    let n = r.len() - m;
    assert!(n < m && m.is_multiple_of(n));
    let (e, s) = r.split_at_mut(m);
    let (e0, mid) = e.split_at_mut(n);
    for blk in mid.chunks_exact(n) {
        for (&x, s) in blk.iter().zip(s.iter_mut()) {
            // Both are below `q` in magnitude.
            *s = p.reduce(*s - x);
        }
    }
    let (h, hq) = half(p);
    for (lo, hi) in e0.iter_mut().zip(s) {
        let x = *lo;
        (*lo, *hi) = (p.mont(*hi + x, h, hq), p.mont(*hi - x, h, hq));
    }
}

#[inline(always)]
pub(crate) fn garner([r1, r2, r3]: [&mut [i32]; 3]) {
    let ([p1, p2, p3], g) = (PRIMES, GARNER);
    debug_assert!(r1.len() == r2.len() && r2.len() == r3.len());
    for ((x1, x2), x3) in r1.iter_mut().zip(r2.iter_mut()).zip(r3.iter_mut()) {
        // Only `a` must be in `[0, q1)`. `b - a` and `c - a` are above `-(q1 + q2)` and
        // below `q2`, `t - v2` is below `1.75 q2` in magnitude: all below 2^31.
        let (a, b, c) = (p1.normalize(*x1), *x2, *x3);
        let v2 = p2.normalize(p2.mont(b - a, g.c12, g.c12q));
        let t = p3.mont(c - a, g.c13, g.c13q);
        let v3 = p3.normalize(p3.mont(t - v2, g.c23, g.c23q));
        (*x1, *x2, *x3) = (a, v2, v3);
    }
}

impl Kernels {
    pub fn portable() -> Self {
        Kernels {
            load: portable::load,
            forward: portable::forward,
            forward_nega: portable::forward_nega,
            inverse: portable::inverse,
            inverse_nega: portable::inverse_nega,
            pointwise: portable::pointwise,
            square: portable::square,
            garner: portable::garner,
            load_add: portable::load_add,
            fold_sub: portable::fold_sub,
            halves: portable::halves,
            pair: portable::pair,
        }
    }
}
