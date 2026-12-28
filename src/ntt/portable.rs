//! The transform kernels in plain Rust, one lane per element, so LLVM vectorizes the
//! stage loops (4-wide `smull` on aarch64). See [`super::Kernels`] for the contracts.
//!
//! Values passed between kernels stay in `(-q, q)`: a sum or difference of two such
//! values is below `2^31`, which [`Prime::reduce`] and [`Prime::mont`] accept. Inside
//! `forward` and `forward_nega`, values between stages can reach `2 q` (see
//! [`reduces_x`]).

use super::tables::Prime;
#[cfg(test)]
use super::tables::{PRIMES, Twiddles};

#[cfg(any(
    test,
    feature = "__internals",
    kani,
    not(any(
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        all(target_arch = "wasm32", target_feature = "simd128")
    ))
))]
mod kernels;
#[cfg(any(
    test,
    feature = "__internals",
    kani,
    not(any(
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        all(target_arch = "wasm32", target_feature = "simd128")
    ))
))]
pub(crate) use kernels::{
    fold_sub, forward, forward_nega, garner, halves, inverse, inverse_nega, load, pair, pointwise,
    square,
};
#[cfg(any(test, all(target_arch = "x86_64", target_feature = "sse2")))]
pub(crate) use kernels::{small_forward, small_inverse};

/// Cache-blocking chunk size in elements (16 KiB of `i32`s) for CT/GS transforms.
/// Once a sub-block reaches this size, all inner stages run depth-first while the block
/// stays resident in L1 cache.
pub(crate) const L1_BLOCK: usize = 4096;

/// Inverse twiddle index for forward block index `b` (`b >= 1`): if `b = m + j` with `m`
/// a power of two and `0 <= j < m`, `zeta_inv[b] = -zeta[2 m - 1 - j] = -zeta[3 m - 1 - b]`.
/// The GS butterfly computes `(v - u) * zeta[inv_idx(b)]` to avoid negating `zeta`.
#[inline(always)]
pub(crate) fn inv_idx(b: usize) -> usize {
    debug_assert!(b >= 1);
    let m = 1usize << b.ilog2();
    3 * m - 1 - b
}
/// A 32-bit coefficient mod `q`, in `(-q, q)`.
#[inline(always)]
pub(crate) fn load_one(c: u32, p: Prime) -> i32 {
    p.reduce(lift(c, p))
}

/// `c mod q` as an `i32` of magnitude below `2^31`.
#[inline(always)]
fn lift(c: u32, p: Prime) -> i32 {
    // As `i32`, `c >= 2^31` reads `c - 2^32`. Adding `2^32 mod q` restores `c mod q` and
    // stays above `-2^31`.
    let x = c as i32;
    x + ((x >> 31) & p.r32)
}

/// Whether stage `s` (0-indexed from the outermost stage `h = n / 2`) of forward CT
/// reduces `x` before its butterflies `x ± mont(y, w)`: `s` odd. Only the last stage
/// (`h = 1`) also reduces its outputs.
///
/// With `|w| <= q / 2`, `|mont(y, w)| <= |y| q / 2^33 + q / 2`, and every prime has
/// `q / 2^32 < 0.2325`. The input is in `(-q, q)`, so stage `s = 0` (`w = 1` for cyclic
/// or `w = zeta[1]` for negacyclic) stores less than `2 q`. A stage that reduces `x` to
/// `q / 2 + 32` from below `2 q + 128` stores less than `q + 0.2325 q + 32 < 1.25 q`
/// (and at most `q + 64` in the `w = 1` block, which reduces both `x` and `y`). The next
/// stage adds or subtracts below `0.5 q + 0.1454 q` (storing below `1.9 q`), or doubles
/// the `w = 1` block to at most `2 q + 128 < 2^31`. The last stage's sums fit in `i32`
/// either way, and their reductions return the output to `(-q, q)`. `ntt::proofs` checks
/// both kinds of butterfly for every prime.
#[inline(always)]
pub(crate) fn reduces_x(stage: u32) -> bool {
    stage % 2 == 1
}

/// Adds (or, with `sub`, subtracts) the 32-bit halves of `limbs` to `dst`, element by
/// element, reduced. Requires `dst.len() >= 2 * limbs.len()`; the rest of `dst` is kept.
#[inline(always)]
pub(crate) fn load_add(dst: &mut [i32], limbs: &[u64], p: Prime, sub: bool) {
    assert!(dst.len() >= 2 * limbs.len());
    let s = if sub { -1 } else { 1 };
    for (d, &l) in dst.as_chunks_mut::<2>().0.iter_mut().zip(limbs) {
        // `|d| < q` and a loaded value is at most `q / 2 + 32`: the sum is below 2^31.
        d[0] = p.reduce(d[0] + s * load_one(l as u32, p));
        d[1] = p.reduce(d[1] + s * load_one((l >> 32) as u32, p));
    }
}

/// `1 / 2` in Montgomery form, `2^31 mod q`, balanced, and its companion.
pub(crate) fn half(p: Prime) -> (i32, i32) {
    let h = p.to_mont((p.q as u32).div_ceil(2));
    (h, p.wq(h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntt::tables::Tables;
    use crate::ntt::tables::tests::{modq, pow, samples};
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    /// The root of unity of order `n` that [`Tables`] uses, as a plain residue.
    fn root(p: Prime, t: &Twiddles, n: usize) -> u64 {
        let q = p.q as u64;
        if n == 2 {
            return q - 1;
        }
        // `zeta[n / 4]` has bitrev(n / 4, log - 1) = 1, so it is `w_n` in Montgomery form.
        modq(t.get(n / 4, p) as i128, p.q) * pow(1 << 32, q - 2, q) % q
    }

    fn bitrev(i: usize, log: u32) -> usize {
        i.reverse_bits() >> (usize::BITS - log)
    }

    #[test]
    fn forward_is_a_dft() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(20);
        let tables = Tables::new(7);
        for (p, tw) in PRIMES.into_iter().zip(&tables.tw) {
            for log in 1..=7 {
                let n = 1 << log;
                let x: Vec<i32> = samples(&mut rng, p.q, n)[..n].to_vec();
                let mut a = x.clone();
                forward(&mut a, p, tw);
                let w = root(p, tw, n);
                let q = p.q as u64;
                for (j, &got) in a.iter().enumerate() {
                    let wk = pow(w, bitrev(j, log) as u64, q);
                    let want = x
                        .iter()
                        .rev()
                        .fold(0, |acc, &v| (acc * wk + modq(v as i128, p.q)) % q);
                    assert_eq!(modq(got as i128, p.q), want, "n {n}, j {j}");
                    assert!(got.abs() < p.q);
                }
            }
        }
    }

    #[test]
    fn forward_nega_is_a_twisted_dft() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(26);
        let tables = Tables::new(8);
        for (p, tw) in PRIMES.into_iter().zip(&tables.tw) {
            for log in 1..=7 {
                let n = 1 << log;
                let x: Vec<i32> = samples(&mut rng, p.q, n)[..n].to_vec();
                let mut a = x.clone();
                forward_nega(&mut a, p, tw);
                // Negacyclic frequencies are odd powers of `w_(2n)`: `w^(2*bitrev(j, log) + 1)`.
                let w = root(p, tw, 2 * n);
                let q = p.q as u64;
                for (j, &got) in a.iter().enumerate() {
                    let exp = 2 * bitrev(j, log) as u64 + 1;
                    let wk = pow(w, exp, q);
                    let want = x
                        .iter()
                        .rev()
                        .fold(0, |acc, &v| (acc * wk + modq(v as i128, p.q)) % q);
                    assert_eq!(modq(got as i128, p.q), want, "n {n}, j {j}");
                    assert!(got.abs() < p.q);
                }
            }
        }
    }

    #[test]
    fn inverse_undoes_forward() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(21);
        let tables = Tables::new(16);
        for (p, tw) in PRIMES.into_iter().zip(&tables.tw) {
            for log in 1..=16 {
                let n = 1 << log;
                let x = samples(&mut rng, p.q, n)[..n].to_vec();
                let mut a = x.clone();
                forward(&mut a, p, tw);
                inverse(&mut a, p, tw);
                for (&got, &x) in a.iter().zip(&x) {
                    assert_eq!(
                        modq(got as i128, p.q),
                        modq(x as i128 * n as i128, p.q),
                        "n {n}"
                    );
                    assert!(got.abs() < p.q);
                }
                if log < 16 {
                    let mut a = x.clone();
                    forward_nega(&mut a, p, tw);
                    inverse_nega(&mut a, p, tw);
                    for (&got, &x) in a.iter().zip(&x) {
                        assert_eq!(
                            modq(got as i128, p.q),
                            modq(x as i128 * n as i128, p.q),
                            "nega n {n}"
                        );
                        assert!(got.abs() < p.q);
                    }
                }
            }
        }
    }

    #[test]
    fn pointwise_scales() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(22);
        for p in PRIMES {
            for n in [8, 64, 1 << 10] {
                let x = samples(&mut rng, p.q, n)[..n].to_vec();
                let y = samples(&mut rng, p.q, n)[..n].to_vec();
                let mut a = x.clone();
                pointwise(&mut a, &y, p);
                let q = p.q as u64;
                let ninv = pow(n as u64, q - 2, q) as i128;
                for ((&got, &x), &y) in a.iter().zip(&x).zip(&y) {
                    assert_eq!(
                        modq(got as i128, p.q),
                        modq(x as i128 * y as i128 * ninv, p.q)
                    );
                    assert!(got.abs() < p.q);
                }
                let (mut a, mut b) = (x.clone(), x.clone());
                square(&mut a, p);
                pointwise(&mut b, &x, p);
                assert_eq!(a, b, "square, n {n}");
            }
        }
    }

    #[test]
    fn load_reduces() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(23);
        let mut limbs = vec![0, u64::MAX, 1 << 63, (1 << 31) | (1 << 63), 0x8000_0000];
        limbs.extend((0..100).map(|_| rng.next_u64()));
        for p in PRIMES {
            let mut dst = vec![0x5A5A_5A5A; 2 * limbs.len() + 7];
            load(&mut dst, &limbs, p);
            for (i, &got) in dst.iter().enumerate() {
                let c = limbs
                    .get(i / 2)
                    .map_or(0, |&l| (l >> (32 * (i % 2))) as u32);
                assert_eq!(modq(got as i128, p.q), c as u64 % p.q as u64, "{i}");
                assert!(got.abs() < p.q);
            }
        }
    }

    /// Regression test: in the `w = 1` block of `forward`, `p.reduce` can return up to
    /// `q / 2 + 2` (within `q / 2 + 32`), so two consecutive `w = 1` additions can exceed
    /// `2 q` by a few units (e.g. `2 * q1 + 6` for `a = [249_561_089; 16]`) while staying
    /// well below `2^31`.
    #[test]
    fn forward_handles_barrett_slack_in_unit_block() {
        let tables = Tables::new(5);
        for (p, tw) in PRIMES.into_iter().zip(&tables.tw) {
            let quarter = (p.q / 4 + 1).min(p.q - 1);
            for val in [quarter, -quarter, p.q - 1, 1 - p.q] {
                for n in [16usize, 32] {
                    let x = vec![val; n];
                    let mut a = x.clone();
                    forward(&mut a, p, tw);
                    inverse(&mut a, p, tw);
                    for (&got, &orig) in a.iter().zip(&x) {
                        assert_eq!(
                            modq(got as i128, p.q),
                            modq(orig as i128 * n as i128, p.q),
                            "q {}, val {val}, n {n}",
                            p.q
                        );
                        assert!(got.abs() < p.q);
                    }
                }
            }
        }
    }
}
