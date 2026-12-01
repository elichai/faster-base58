//! The three NTT primes, their scalar arithmetic, and twiddle tables.
//!
//! Residues are `i32` values, not always reduced. [`Prime::mont`] and [`Prime::reduce`]
//! state the inputs they accept and the outputs they guarantee. The transforms keep
//! every stored value in `(-q, q)`.

use alloc::boxed::Box;
#[cfg(test)]
use alloc::vec::Vec;

#[cfg(feature = "cache")]
pub(super) mod cache;

/// Every prime is `1 mod 2^MAX_LOG`, so transforms have at most `2^MAX_LOG` points.
pub(crate) const MAX_LOG: u32 = 23;

/// Barrett shift: [`Prime::reduce`] estimates `x / q` as
/// `round(floor(x * v / 2^31) / 2^S)`.
pub(crate) const S: i32 = 26;

/// Primes below `2^30` that are `1 mod 2^23`, each with a root of unity of order exactly
/// `2^23`. Their product is about `2^89.35`.
const PRIMES_AND_ROOTS: [(u32, u32); 3] = [
    (998_244_353, 15_311_432),
    (897_581_057, 872_686_320),
    (880_803_841, 273_508_579),
];

pub(crate) const PRIMES: [Prime; 3] = [
    Prime::new(PRIMES_AND_ROOTS[0].0),
    Prime::new(PRIMES_AND_ROOTS[1].0),
    Prime::new(PRIMES_AND_ROOTS[2].0),
];

#[derive(Clone, Copy, Debug)]
pub(crate) struct Prime {
    pub q: i32,
    /// `q^-1 mod 2^32`.
    pub qinv: i32,
    /// `round(2^(31 + S) / q)`.
    pub v: i32,
    /// `2^32 mod q`, the Montgomery form of 1.
    pub r32: i32,
}

impl Prime {
    const fn new(q: u32) -> Self {
        // `q * q = 1 mod 8` for odd `q`, and each Newton step doubles the correct bits.
        let mut qinv = q;
        let mut i = 0;
        while i < 4 {
            qinv = qinv.wrapping_mul(2u32.wrapping_sub(q.wrapping_mul(qinv)));
            i += 1;
        }
        let q64 = q as u64;
        Prime {
            q: q as i32,
            qinv: qinv as i32,
            v: (((1u64 << (31 + S)) + q64 / 2) / q64) as i32,
            r32: ((1u64 << 32) % q64) as i32,
        }
    }

    /// `a * w / 2^32 mod q`: exactly `(a * w - m * q) / 2^32` for `m = a * wq mod 2^32`,
    /// with `wq = self.wq(w)`.
    ///
    /// `m * q = a * w mod 2^32`, so the division is exact. For `|a| < 2^31` and
    /// `|w| <= q / 2`, or for `|a|, |w| < q`, the magnitude is below
    /// `(2^30 q + 2^31 q) / 2^32 = 0.75 q`.
    #[inline(always)]
    pub fn mont(self, a: i32, w: i32, wq: i32) -> i32 {
        let m = a.wrapping_mul(wq) as i64;
        ((a as i64 * w as i64 - m * self.q as i64) >> 32) as i32
    }

    /// `w * q^-1 mod 2^32`, the companion [`Prime::mont`] needs for `w`.
    #[inline(always)]
    pub const fn wq(self, w: i32) -> i32 {
        w.wrapping_mul(self.qinv)
    }

    /// `x mod q`, with magnitude at most `q / 2 + 32`, for any `x`.
    ///
    /// `floor(x * v / 2^31) = x * 2^S / q + d` with `-1.5 < d <= 0.5`, so the estimate
    /// is within `1/2 + 2^-25` of `x / q`.
    #[inline(always)]
    pub fn reduce(self, x: i32) -> i32 {
        let t = ((x as i64 * self.v as i64) >> 31) as i32;
        let t = (t + (1 << (S - 1))) >> S;
        x.wrapping_sub(t.wrapping_mul(self.q))
    }

    /// Maps `(-q, q)` to `[0, q)`.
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
    #[inline(always)]
    pub fn normalize(self, x: i32) -> i32 {
        x + ((x >> 31) & self.q)
    }

    /// `x * 2^32 mod q` for `x < q`, balanced: magnitude at most `(q - 1) / 2`.
    pub const fn to_mont(self, x: u32) -> i32 {
        let q = self.q as u64;
        balance(((x as u64) << 32) % q, q)
    }

    /// `k = 2^64 / n mod q` and its companion: `mont(mont(a, b, bq), k, kq) = a b / n`.
    /// Requires `n` to be a power of two dividing `2^23`.
    pub fn scale(self, n: usize) -> (i32, i32) {
        debug_assert!(n.is_power_of_two() && n <= 1usize << MAX_LOG);
        let q = self.q as u64;
        // `n` divides `q - 1`, so `n * (q - (q - 1) / n) = 1 mod q`.
        let inv = q - (q - 1) / n as u64;
        let k = balance((((inv << 32) % q) << 32) % q, q);
        (k, self.wq(k))
    }

    /// Maps `(-q, q)` to `[-(q - 1) / 2, (q - 1) / 2]`.
    #[inline(always)]
    pub(crate) fn balance(self, x: i32) -> i32 {
        let h = self.q / 2;
        if x > h {
            x - self.q
        } else if x < -h {
            x + self.q
        } else {
            x
        }
    }
}

/// `x < q` as a balanced `i32`.
const fn balance(x: u64, q: u64) -> i32 {
    if x > q / 2 {
        (x as i64 - q as i64) as i32
    } else {
        x as i32
    }
}

/// Factor split exponent `K`: `lo` holds `zeta[0..min(2^(log - 1), 2^K)]` and `hi` holds
/// `zeta[h << K]` for `0 <= h < 2^(log - 1) >> K`.
///
/// Must satisfy `FACTOR_SHIFT >= 11` (`FACTOR_LO_LEN >= L1_BLOCK / 2 = 2048`) so outer
/// stages above `L1_BLOCK` and small transforms (`n < L1_BLOCK`) stay inside `lo`.
/// `K = 14` (195 KiB max across 3 primes at `log = 23`) avoids factoring through `n = 32768`
/// cyclic and stays within ~1-3% of flat tables on M5 Pro while cutting 4 MiB peak heap by
/// 5.8-7.9 MiB. `K = 11` (48 KiB max) saves another ~168 KiB but cost 2-6% on M5 Pro.
pub(crate) const FACTOR_SHIFT: u32 = 14;
pub(crate) const FACTOR_LO_LEN: usize = 1 << FACTOR_SHIFT;

const _: () = {
    assert!(FACTOR_SHIFT >= 11 && FACTOR_SHIFT < MAX_LOG - 1);
    // Every valid transform up to `MAX_LOG` has chunk base `g < 2^MAX_LOG / L1_BLOCK`
    // (for cyclic, negacyclic, and `inv_idx(g)`). Requiring `max_chunks * 8 <= FACTOR_LO_LEN`
    // guarantees `(g + 1) * m <= lo.len()` for all `m <= 8`, so any factored stage in
    // `fill_chunk_twiddles` has power-of-two `m >= 16`.
    let max_chunks = 1usize << (MAX_LOG - super::portable::L1_BLOCK.trailing_zeros());
    assert!(max_chunks * 8 <= FACTOR_LO_LEN);
};

/// Fills `buf` of power-of-two length `len` with `zeta[i << shift_offset]` for `0 <= i < len`,
/// balanced in `[-(q - 1) / 2, (q - 1) / 2]`.
fn fill_dyadic(buf: &mut [i32], p: Prime, root: u32, shift_offset: u32) {
    let (len, q) = (buf.len(), p.q as u64);
    debug_assert!(len.is_power_of_two());
    buf[0] = p.balance(p.r32);
    let mut m = 1;
    while m < len {
        // `root^(2^(MAX_LOG - 2 - shift_offset) / m)` has order `4 * (m << shift_offset)`:
        // `zeta[(m + j) << shift_offset] = zeta[j << shift_offset] * w_(4 * (m << shift_offset))`.
        let shift = MAX_LOG - 2 - shift_offset - m.trailing_zeros();
        let w = (0..shift).fold(root as u64, |w, _| w * w % q) as u32;
        let wm = p.to_mont(w);
        let wmq = p.wq(wm);
        let (prev, next) = buf.split_at_mut(m);
        for (dst, &src) in next[..m].iter_mut().zip(prev.iter()) {
            *dst = p.balance(p.mont(src, wm, wmq));
        }
        m *= 2;
    }
}

/// Factored Montgomery twiddles for one prime and transforms of up to `2^log` points.
///
/// Logically represents `zeta[b] = w_N^(bitrev(b, log - 1))` in balanced Montgomery form
/// (`|zeta[b]| <= (q - 1) / 2`) for `0 <= b < N / 2 = 2^(log - 1)`. Because
/// `bitrev((hi << K) + lo, L) = bitrev(hi << K, L) + bitrev(lo, L)`, every entry factors
/// exactly as `zeta[(hi << K) + lo] = balance(mont(zeta[hi << K], zeta[lo]))`.
///
/// Both `lo` (`zeta[0..min(N/2, 2^K)]`) and `hi` (`zeta[h << K]` when `N/2 > 2^K`) are
/// stored back-to-back in one boxed slice, and both are independent of `log`, so a smaller
/// table's `lo` and `hi` are exact prefixes of a larger table's.
///
/// Inverse roots need no separate table: `zeta[0] = to_mont(1)`, and for every dyadic
/// interval `m = 1, 2, 4, ..` and `0 <= j < m`, `zeta[m + j]^-1 = -zeta[2 m - 1 - j]`.
/// Montgomery companions are derived with [`Prime::wq`] when loaded.
pub(crate) struct Twiddles {
    data: Box<[i32]>,
}

impl Twiddles {
    /// Low factor slice `zeta[0..min(2^(log - 1), FACTOR_LO_LEN)]`.
    #[inline(always)]
    pub(super) fn lo(&self) -> &[i32] {
        let lo_len = self.data.len().min(FACTOR_LO_LEN);
        &self.data[..lo_len]
    }

    /// High factor slice `zeta[h << FACTOR_SHIFT]`, empty when `2^(log - 1) <= FACTOR_LO_LEN`.
    #[inline(always)]
    pub(super) fn hi(&self) -> &[i32] {
        let lo_len = self.data.len().min(FACTOR_LO_LEN);
        &self.data[lo_len..]
    }

    /// Logical number of twiddles `2^(log - 1)` represented by this table.
    #[inline(always)]
    pub(super) fn len(&self) -> usize {
        if self.data.len() <= FACTOR_LO_LEN {
            self.data.len()
        } else {
            (self.data.len() - FACTOR_LO_LEN) << FACTOR_SHIFT
        }
    }

    /// Backing storage length in `i32`s (`lo().len() + hi().len()`).
    #[cfg(any(test, all(feature = "cache", feature = "__internals")))]
    #[inline(always)]
    pub(super) fn storage_len(&self) -> usize {
        self.data.len()
    }

    /// Exact balanced Montgomery twiddle `zeta[idx]`.
    #[inline(always)]
    pub(super) fn get(&self, idx: usize, p: Prime) -> i32 {
        let lo_idx = idx & (FACTOR_LO_LEN - 1);
        let hi_idx = idx >> FACTOR_SHIFT;
        if hi_idx == 0 {
            self.lo()[lo_idx]
        } else if lo_idx == 0 {
            self.hi()[hi_idx]
        } else {
            let hi = self.hi()[hi_idx];
            let lo = self.lo()[lo_idx];
            p.balance(p.mont(hi, lo, p.wq(lo)))
        }
    }

    /// Storage elements (`lo_len + hi_len`) for one prime at `log`.
    #[cfg(test)]
    pub(super) const fn storage_len_for(log: u32) -> usize {
        let total = 1usize << (log - 1);
        if total <= FACTOR_LO_LEN {
            total
        } else {
            FACTOR_LO_LEN + (total >> FACTOR_SHIFT)
        }
    }

    fn new(p: Prime, root: u32, log: u32) -> Self {
        let total = 1usize << (log - 1);
        let lo_len = total.min(FACTOR_LO_LEN);
        let hi_len = if total > FACTOR_LO_LEN {
            total >> FACTOR_SHIFT
        } else {
            0
        };
        let mut data = vec![0; lo_len + hi_len].into_boxed_slice();
        let (lo, hi) = data.split_at_mut(lo_len);
        fill_dyadic(lo, p, root, 0);
        if !hi.is_empty() {
            fill_dyadic(hi, p, root, FACTOR_SHIFT);
        }
        Twiddles { data }
    }
}

/// Twiddles for all three primes.
pub(crate) struct Tables {
    /// The tables serve transforms of up to `2^log` points.
    pub log: u32,
    pub tw: [Twiddles; 3],
}

impl Tables {
    /// Requires `1 <= log <= MAX_LOG`.
    pub fn new(log: u32) -> Self {
        Tables {
            log,
            tw: Self::twiddles(log),
        }
    }

    pub(super) fn twiddles<const N: usize>(log: u32) -> [Twiddles; N] {
        assert!((1..=MAX_LOG).contains(&log), "log = {log}");
        core::array::from_fn(|i| Twiddles::new(PRIMES[i], PRIMES_AND_ROOTS[i].1, log))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    pub(crate) fn pow(mut b: u64, mut e: u64, q: u64) -> u64 {
        let mut r = 1;
        b %= q;
        while e > 0 {
            if e & 1 == 1 {
                r = r * b % q;
            }
            b = b * b % q;
            e >>= 1;
        }
        r
    }

    /// `x mod q` in `[0, q)`.
    pub(crate) fn modq(x: i128, q: i32) -> u64 {
        x.rem_euclid(q as i128) as u64
    }

    #[test]
    fn primes_and_roots() {
        let mut product = 1u128;
        for (q, root) in PRIMES_AND_ROOTS {
            let q = q as u64;
            assert!(q < 1 << 30 && (q - 1).is_multiple_of(1 << 23), "{q}");
            let prime = (2..)
                .take_while(|d| d * d <= q)
                .all(|d| !q.is_multiple_of(d));
            assert!(prime, "{q} is not prime");
            // root^(2^22) = -1, so the order is exactly 2^23.
            assert_eq!(pow(root as u64, 1 << 22, q), q - 1, "{q}");
            product *= q as u128;
        }
        assert!(product > 1 << 89);
    }

    #[test]
    fn constants() {
        for p in PRIMES {
            let q = p.q as u64;
            assert_eq!(p.q.wrapping_mul(p.qinv), 1);
            assert_eq!(p.r32 as u64, (1 << 32) % q);
            assert_eq!(p.v as u64, ((1u64 << (31 + S)) + q / 2) / q);
            for log in 0..=MAX_LOG {
                let n = 1usize << log;
                let (k, kq) = p.scale(n);
                assert_eq!(kq, p.wq(k));
                assert_eq!(
                    modq(k as i128 * n as i128, p.q),
                    modq(1 << 64, p.q),
                    "n = {n}"
                );
            }
        }
    }

    /// Covers the complete legal length domain, including 1 and `2^MAX_LOG`.
    #[test]
    fn scale_matches_integer_division() {
        for p in PRIMES {
            let q = p.q as u128;
            for log in 0..=MAX_LOG {
                let n = 1usize << log;
                let (k, kq) = p.scale(n);
                let residue = ((1u128 << 64) / n as u128) % q;
                let want = if 2 * residue > q {
                    residue as i128 - q as i128
                } else {
                    residue as i128
                };
                assert_eq!(k as i128, want, "q {q}, log {log}");
                assert!((k as i64).abs() <= (p.q / 2) as i64);
                assert_eq!((kq as u32).wrapping_mul(p.q as u32), k as u32);

                let edges = [0, 1, -1, p.q - 1, 1 - p.q, p.q / 2, -(p.q / 2)];
                for a in edges {
                    for b in edges {
                        let product = p.mont(p.mont(a, b, p.wq(b)), k, kq);
                        assert_eq!(
                            modq(product as i128 * n as i128, p.q),
                            modq(a as i128 * b as i128, p.q),
                            "q {q}, log {log}, a {a}, b {b}"
                        );
                        assert!((product as i64).abs() < p.q as i64);
                    }
                }
            }
        }
    }

    #[test]
    #[cfg_attr(debug_assertions, should_panic(expected = "n.is_power_of_two()"))]
    #[cfg_attr(not(debug_assertions), should_panic(expected = "divide by zero"))]
    fn scale_rejects_zero() {
        PRIMES[0].scale(0);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "n.is_power_of_two()")]
    fn scale_rejects_non_power_of_two() {
        PRIMES[0].scale(3);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "n <= 1usize << MAX_LOG")]
    fn scale_rejects_length_above_max_log() {
        PRIMES[0].scale(1usize << (MAX_LOG + 1));
    }

    /// A smaller table is a prefix of a larger one, which [`Tables::cached`] relies on.
    #[test]
    fn smaller_tables_are_prefixes() {
        let big = Tables::new(18);
        for log in [1, 5, 10, 12, 13, 15, 17] {
            let small = Tables::new(log);
            for ((p, s), b) in PRIMES.into_iter().zip(&small.tw).zip(&big.tw) {
                assert_eq!(s.lo(), &b.lo()[..s.lo().len()], "lo, log {log}");
                assert_eq!(s.hi(), &b.hi()[..s.hi().len()], "hi, log {log}");
                let limit = s.len().min(8192);
                for idx in 0..limit {
                    assert_eq!(s.get(idx, p), b.get(idx, p), "log {log}, idx {idx}");
                }
            }
        }
    }

    /// Values of magnitude below `bound`: the edges, then `count` random ones.
    pub(crate) fn samples(rng: &mut Xoshiro256PlusPlus, bound: i32, count: usize) -> Vec<i32> {
        let edges = [0, 1, -1, bound - 1, 1 - bound, bound / 2, -bound / 2];
        let span = 2 * bound as u64 - 1;
        let offset = bound as i64 - 1;
        let random = (0..count).map(|_| ((rng.next_u64() % span) as i64 - offset) as i32);
        edges.into_iter().chain(random).collect()
    }

    #[test]
    fn mont_is_exact_and_bounded() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(10);
        for p in PRIMES {
            let wide = samples(&mut rng, i32::MAX, 2000);
            let half = samples(&mut rng, p.q / 2 + 1, 200);
            let small = samples(&mut rng, p.q, 2000);
            let pairs = wide.iter().flat_map(|&a| half.iter().map(move |&w| (a, w)));
            for (a, w) in pairs.chain(small.iter().zip(small.iter().rev()).map(|(&a, &w)| (a, w))) {
                let r = p.mont(a, w, p.wq(w));
                assert!(4 * (r as i64).abs() < 3 * p.q as i64, "{a} * {w}: {r}");
                assert_eq!(
                    modq((r as i128) << 32, p.q),
                    modq(a as i128 * w as i128, p.q)
                );
            }
        }
    }

    #[test]
    fn reduce_is_bounded() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(11);
        for p in PRIMES {
            let edges = [
                i32::MIN,
                i32::MAX,
                p.q / 2,
                p.q / 2 + 1,
                -(p.q / 2) - 1,
                3 * (p.q / 2),
            ];
            for x in edges
                .into_iter()
                .chain(samples(&mut rng, i32::MAX, 100_000))
            {
                let r = p.reduce(x);
                assert!(r.abs() <= p.q / 2 + 32, "{x}: {r}");
                assert_eq!(modq(r as i128, p.q), modq(x as i128, p.q));
            }
        }
    }

    #[test]
    fn twiddle_heap_budget() {
        assert!(size_of::<Twiddles>() <= 2 * size_of::<usize>());
        for log in [12, 15, 16, 18, 21, MAX_LOG] {
            let t = Tables::new(log);
            for tw in &t.tw {
                assert_eq!(tw.len(), 1 << (log - 1));
                assert_eq!(tw.storage_len(), Twiddles::storage_len_for(log));
            }
            let bytes =
                t.tw.iter()
                    .map(|tw| tw.storage_len() * size_of::<i32>())
                    .sum::<usize>();
            let expected = 3 * Twiddles::storage_len_for(log) * size_of::<i32>();
            assert_eq!(bytes, expected, "log {log}");
            assert!(
                bytes <= 200 * 1024,
                "log {log}, factored twiddle heap: {bytes} bytes"
            );
        }
    }

    #[test]
    fn twiddles() {
        for log in (1..=12).chain([13, 15, 16, 17]) {
            let t = Tables::new(log);
            for ((p, (_, root)), tw) in PRIMES.iter().zip(PRIMES_AND_ROOTS).zip(&t.tw) {
                let q = p.q as u64;
                let r = (1u64 << 32) % q;
                let n = 1usize << log;
                let len = n / 2;
                let w = pow(root as u64, (1 << MAX_LOG) / n as u64, q);
                let bits = log - 1;
                let zeta: Vec<i32> = (0..len).map(|b| tw.get(b, *p)).collect();
                for (b, &z) in zeta.iter().enumerate() {
                    let rev = if bits == 0 {
                        0
                    } else {
                        b.reverse_bits() >> (usize::BITS - bits)
                    };
                    let want = pow(w, rev as u64, q) * r % q;
                    assert_eq!(modq(z as i128, p.q), want, "log {log}, b {b}");
                    assert!(z.abs() <= p.q / 2);
                }
                // Dyadic inverse identity: zeta[m + j] * (-zeta[2m - 1 - j]) = 2^64 mod q.
                let r2 = r * r % q;
                let mut m = 1;
                while m < zeta.len() {
                    for j in 0..m {
                        let prod = zeta[m + j] as i128 * (-zeta[2 * m - 1 - j]) as i128;
                        assert_eq!(modq(prod, p.q), r2, "log {log}, m {m}, j {j}");
                        let b = m + j;
                        if 2 * b + 1 < zeta.len() {
                            let sq = p.mont(zeta[2 * b], zeta[2 * b], p.wq(zeta[2 * b]));
                            assert_eq!(modq(sq as i128, p.q), modq(zeta[b] as i128, p.q));
                        }
                    }
                    m *= 2;
                }
            }
        }
        // Spot-check MAX_LOG = 23 across the full index range including edges and high blocks.
        let t = Tables::new(MAX_LOG);
        let bits = MAX_LOG - 1;
        for ((p, (_, root)), tw) in PRIMES.iter().zip(PRIMES_AND_ROOTS).zip(&t.tw) {
            let q = p.q as u64;
            let r = (1u64 << 32) % q;
            let len = 1usize << bits;
            let mut indices = vec![
                0,
                1,
                FACTOR_LO_LEN - 1,
                FACTOR_LO_LEN,
                FACTOR_LO_LEN + 1,
                len / 2 - 1,
                len / 2,
                len - 2,
                len - 1,
            ];
            for hi in [1, 2, 3, 7, 15, tw.hi().len() - 2, tw.hi().len() - 1] {
                for lo in [0, 1, 2, 17, FACTOR_LO_LEN / 2, FACTOR_LO_LEN - 1] {
                    indices.push((hi << FACTOR_SHIFT) + lo);
                }
            }
            for b in indices {
                let z = tw.get(b, *p);
                let rev = b.reverse_bits() >> (usize::BITS - bits);
                let want = pow(root as u64, rev as u64, q) * r % q;
                assert_eq!(modq(z as i128, p.q), want, "MAX_LOG, b {b}");
                assert!(z.abs() <= p.q / 2);
                if b >= 1 {
                    let inv = tw.get(crate::ntt::portable::inv_idx(b), *p);
                    let prod = z as i128 * (-inv) as i128;
                    assert_eq!(modq(prod, p.q), r * r % q, "MAX_LOG inv, b {b}");
                }
            }
        }
    }

    /// A cached table serves at least the size asked for, and stays: asking for its own
    /// size returns it. Other tests may have cached larger tables first, so the sizes
    /// returned depend on test order; these properties do not.
    #[cfg(feature = "cache")]
    #[test]
    fn cache_builds_once() {
        for log in [3, 12, 6, 9, 12] {
            let a = Tables::cached(log);
            assert!(a.log >= log, "log {log}");
            assert!(core::ptr::eq(a, Tables::cached(a.log)), "log {log}");
        }
    }
}
