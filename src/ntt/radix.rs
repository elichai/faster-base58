//! Binary-to-base58 conversion by multiplication in the destination radix. A binary
//! split is free: recursively convert `hi` and `lo`, then form `hi * 256^k + lo` in
//! base 58^5. The powers and their transforms live for this conversion only.
//!
//! This is the multiplication-based radix conversion used, for example, by FLINT's
//! `radix_set_mpn`; it needs no reciprocals or approximate quotient corrections.

#[cfg(all(feature = "constant-time", feature = "__internals"))]
pub(crate) mod tree;

use alloc::vec::Vec;

use super::tables::{MAX_LOG, PRIMES, Prime, Tables, Twiddles};
use super::{Kernels, Plan};
use crate::BufferTooSmall;
use crate::common::ALPHABET;

/// Five Base58 digits per `u32` (`58^5 < PRIMES[2].q`), recovered by three NTT primes.
/// Base `58^3` with two primes and the same `Plan` used 40% more digits/points and
/// measured 1.10-1.30x the time and 1.22-1.51x the peak heap on M5 Pro (12 KiB-4 MiB).
const BASE: u32 = 58u32.pow(5);
const LEAF_BYTES: usize = 64;
/// Products whose shorter operand has fewer digits than this use schoolbook
/// multiplication.
const THRESHOLD: usize = 32;
/// Stack tile length for unbalanced schoolbook multiplication without heap scratch.
const SCHOOLBOOK_TILE: usize = 64;

// A transform has at most 2^23 coefficients. Each ordinary product coefficient
// sums at most 2^22 digit products; three primes therefore determine it exactly.
const MAX_COEFFICIENT: u128 = (1u128 << (MAX_LOG - 1)) * (BASE as u128 - 1).pow(2);
const _: () =
    assert!(MAX_COEFFICIENT < PRIMES[0].q as u128 * PRIMES[1].q as u128 * PRIMES[2].q as u128);
const MAX_SCHOOLBOOK: u64 = (THRESHOLD as u64 - 1) * (BASE as u64 - 1).pow(2);
const _: () =
    assert!(MAX_SCHOOLBOOK + MAX_SCHOOLBOOK / (BASE as u64 - 1) + (BASE as u64) < u64::MAX);

#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ),
    all(target_arch = "x86_64", target_feature = "sse2"),
    target_arch = "wasm32"
))]
mod dispatch {
    use super::*;

    /// Returns `None` before allocating when the division tree is preferable or this
    /// backend's transform limit is exceeded.
    /// `input` has already had its `zeros` leading zero bytes removed.
    pub(in crate::ntt) fn try_encode(
        zeros: usize,
        input: &[u8],
        output: &mut [u8],
    ) -> Option<Result<usize, BufferTooSmall>> {
        if !(supported() && preferred(input.len())) {
            return None;
        }
        encode_with(zeros, input, output, Kernels::best())
    }

    #[cfg(all(feature = "check", feature = "alloc"))]
    pub(in crate::ntt) fn try_encode_staged(
        zeros: usize,
        end: usize,
        output: &mut [u8],
    ) -> Option<Result<usize, BufferTooSmall>> {
        if !(supported() && preferred(end - zeros)) {
            return None;
        }
        let digits = encode_value(zeros, &output[zeros..end], output.len(), Kernels::best())?;
        Some(digits.and_then(|digits| write(zeros, &digits, output)))
    }

    /// Whether this CPU runs the route. On x86 it requires AVX2 or AVX-512F.
    pub(super) fn supported() -> bool {
        core::cfg_select! {
            all(target_arch = "x86_64", target_feature = "sse2") => {
                crate::cpu::avx512f() || crate::cpu::avx2()
            },
            _ => true,
        }
    }

    pub(super) fn min_bytes() -> usize {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        {
            x86_min_bytes(crate::cpu::avx512f())
        }
        #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
        {
            MIN_BYTES
        }
    }

    #[cfg(any(test, all(target_arch = "x86_64", target_feature = "sse2")))]
    pub(super) const fn x86_min_bytes(avx512f: bool) -> usize {
        if avx512f { MIN_BYTES } else { 16 << 10 }
    }

    pub(super) fn preferred(bytes: usize) -> bool {
        preferred_with(bytes, min_bytes())
    }

    /// Select an input by its minimum size and transform-length limit. Negacyclic/cyclic
    /// [`Plan`] pieces keep transform utilization high across every size, so no separate
    /// padding-fraction fallback is needed.
    pub(super) fn preferred_with(bytes: usize, min_bytes: usize) -> bool {
        bytes > min_bytes && layout(bytes).is_some()
    }

    /// The smallest input is larger on x86. On Zen 5 (IFMA Karatsuba in the division
    /// tree, `benches/radix_tune.rs`) this route took 1.23-2.54x the division tree's time
    /// at 4-16 KiB, and less from about 27 KiB. AVX-512 CPUs without IFMA are not measured.
    /// On Wasm the encoders' `ENCODE_THRESHOLD` equals this; native builds enter NTT above
    /// 4096 bytes after the stack-only medium encoder. Under V8 (M5) it took 0.97x the
    /// batched time at 768 bytes with `simd128` (0.83x at 896) and 0.97x at 3072 bytes
    /// without (0.84x at 3328); the division tree beats batched encoding only from about
    /// 3 KiB (`simd128`) and 4.3 KiB (scalar).
    pub(in crate::ntt) const MIN_BYTES: usize = core::cfg_select! {
        target_arch = "x86_64" => 27 << 10,
        all(target_arch = "wasm32", target_feature = "simd128") => 768,
        _ => 3072,
    };
}

#[cfg(any(
    test,
    all(
        any(not(feature = "cache"), feature = "__internals"),
        target_arch = "wasm32"
    )
))]
pub(super) use dispatch::MIN_BYTES;
#[cfg(any(
    test,
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ),
    all(target_arch = "x86_64", target_feature = "sse2"),
    target_arch = "wasm32"
))]
pub(super) use dispatch::try_encode;
#[cfg(all(
    feature = "check",
    feature = "alloc",
    any(
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ),
        all(target_arch = "x86_64", target_feature = "sse2"),
        target_arch = "wasm32"
    )
))]
pub(super) use dispatch::try_encode_staged;

fn power_capacity(bytes: usize) -> usize {
    crate::encode::max_encoded_len(bytes).div_ceil(5)
}

fn layout(bytes: usize) -> Option<(usize, usize, usize)> {
    // This conservative byte limit also makes every sizing expression below fit
    // usize on 32-bit targets. The exact transform-length check follows it.
    if bytes > (1usize << MAX_LOG) * 4 {
        return None;
    }
    let (unit, levels) = crate::dc::split_unit_leaf(bytes, LEAF_BYTES);
    let points = if levels == 0 {
        8
    } else {
        let root_bytes = unit << (levels - 1);
        let root_len = power_capacity(bytes - root_bytes) + power_capacity(root_bytes);
        root_len.max(8).next_power_of_two()
    };
    (points <= 1 << MAX_LOG).then_some((unit, levels, points))
}

pub(super) fn encode_with(
    zeros: usize,
    input: &[u8],
    output: &mut [u8],
    kernels: Kernels,
) -> Option<Result<usize, BufferTooSmall>> {
    let digits = encode_value(zeros, input, output.len(), kernels)?;
    Some(digits.and_then(|digits| write(zeros, &digits, output)))
}

// The digit workspace owns the result before the destination is written.
fn encode_value(
    zeros: usize,
    x: &[u8],
    output_capacity: usize,
    kernels: Kernels,
) -> Option<Result<Vec<u32>, BufferTooSmall>> {
    let (unit, levels, points) = layout(x.len())?;
    let minimum = if x.is_empty() {
        0
    } else {
        crate::encode::min_digits(crate::encode::bits(x))
    };
    if output_capacity
        .checked_sub(zeros)
        .is_none_or(|rem| rem < minimum)
    {
        return Some(Err(BufferTooSmall));
    }
    if levels == 0 {
        return Some(Ok(leaf(x)));
    }
    let log = points.ilog2().max(5);
    #[cfg(feature = "cache")]
    let shared = (log <= super::tables::cache::CACHE_MAX_LOG).then(|| Tables::cached(log));
    #[cfg(not(feature = "cache"))]
    let shared: Option<&Tables> = None;
    let owned;
    let tw = match shared {
        Some(tables) => &tables.tw,
        None => {
            owned = Tables::new(log);
            &owned.tw
        }
    };
    // Product slots need their untrimmed length, even when the power loses a digit.
    let storage_len = power_capacity(unit)
        + (1..levels)
            .map(|i| 2 * power_capacity(unit << (i - 1)))
            .sum::<usize>();
    // Not adopted: skipping `powers[levels - 2]`'s spectrum (`0..levels.saturating_sub(2)`)
    // saved 10-16% peak heap (-4.75 MiB at 4 MiB) but cost 2.0-4.4% warm CPU on M5 Pro
    // and 0.7-3.5% default / 2.3-6.5% cached on Zen 5 (36 KiB-4 MiB).
    let spectrum_len = (0..levels - 1)
        .filter_map(|i| {
            let digits = power_capacity(unit << i);
            (digits >= THRESHOLD).then(|| 3 * Plan::for_points(2 * digits).width())
        })
        .sum::<usize>();
    let child_work = if levels >= 2 {
        let plan = Plan::for_points(2 * power_capacity(unit << (levels - 2)));
        (3 * plan.width(), plan.max_piece())
    } else {
        (0, 0)
    };
    let root_bytes = unit << (levels - 1);
    let root_plan =
        Plan::for_points(power_capacity(x.len() - root_bytes) + power_capacity(root_bytes));
    let root_work = (3 * root_plan.width(), root_plan.max_piece());
    // Children and power squares fit `child_work`. After both root children finish,
    // their spectra are dropped and the whole arena serves the root product.
    let mut arena =
        vec![0; (spectrum_len + child_work.0 + child_work.1).max(root_work.0 + root_work.1)];
    let (spectra, work) = arena.split_at_mut(spectrum_len);
    let (residues, tmp) = work.split_at_mut(child_work.0);
    let mut arithmetic = Arithmetic {
        kernels,
        tw,
        residues,
        tmp: &mut tmp[..child_work.1],
    };
    let mut powers = [Power::default(); crate::dc::MAX_LEVELS];
    let mut storage = vec![0; storage_len];
    let mut spectrum_storage = spectra;
    let (seed, mut remaining) = storage.split_at_mut(power_capacity(unit));
    let mut bytes = [0; LEAF_BYTES + 1];
    bytes[0] = 1;
    let len = leaf_into(&bytes[..unit + 1], seed);
    let mut digits = &seed[..len];
    for (i, slot_power) in powers[..levels].iter_mut().enumerate() {
        // The top power serves only the root; transforming it in work avoids storing it.
        let spectrum = if i + 1 < levels && digits.len() >= THRESHOLD {
            let len = 3 * Plan::for_points(2 * digits.len()).width();
            let slot;
            (slot, spectrum_storage) = spectrum_storage.split_at_mut(len);
            Some(arithmetic.prepare(digits, slot))
        } else {
            None
        };
        *slot_power = Power {
            bytes: unit << i,
            digits,
            spectrum,
        };
        if i + 1 < levels {
            let slot;
            (slot, remaining) = remaining.split_at_mut(2 * digits.len());
            let len = arithmetic.multiply_add(digits, digits, slot, 0, spectrum);
            digits = &slot[..len];
        } else {
            break;
        }
    }
    let powers = &powers[..levels];
    let leaf_cap = power_capacity(unit);
    let half = inplace_capacity(leaf_cap, &powers[..levels - 1]);
    let root_cap = inplace_capacity(leaf_cap, powers);
    let mut digits = vec![0; root_cap];
    let (root, smaller) = powers.split_last().expect("levels is nonzero");
    let power = root.digits;
    let (hi, lo) = x.split_at(x.len() - root.bytes);
    let (lo_buf, hi_buf) = digits.split_at_mut(half);
    let hi_len = convert(hi, smaller, leaf_cap, &mut arithmetic, hi_buf);
    let lo_len = convert(lo, smaller, leaf_cap, &mut arithmetic, lo_buf);
    let Arithmetic { kernels, tw, .. } = arithmetic;
    let (residues, tmp) = arena.split_at_mut(root_work.0);
    let mut arithmetic = Arithmetic {
        kernels,
        tw,
        residues,
        tmp: &mut tmp[..root_work.1],
    };
    let len = arithmetic.multiply_add_inplace(&mut digits, half, hi_len, power, lo_len, None);
    digits.truncate(len);
    Some(Ok(digits))
}

#[derive(Clone, Copy)]
struct Spectrum<'s> {
    plan: Plan,
    primes: [&'s [i32]; 3],
}

#[derive(Clone, Copy, Default)]
struct Power<'a, 's> {
    bytes: usize,
    digits: &'a [u32],
    spectrum: Option<Spectrum<'s>>,
}

struct Arithmetic<'a, 'w> {
    kernels: Kernels,
    tw: &'a [Twiddles],
    residues: &'w mut [i32],
    tmp: &'w mut [i32],
}

impl Arithmetic<'_, '_> {
    fn prepare<'a>(&self, b: &[u32], storage: &'a mut [i32]) -> Spectrum<'a> {
        let plan = Plan::for_points(2 * b.len());
        let width = plan.width();
        assert_eq!(storage.len(), 3 * width);
        let tw = self.tw.first_chunk::<3>().expect("three transform primes");
        let (p0, rest) = storage.split_at_mut(width);
        let (p1, p2) = rest.split_at_mut(width);
        if plan.k == 0 {
            for ((f, p), tw) in [p0, p1, p2].into_iter().zip(PRIMES).zip(tw) {
                load(f, b);
                (self.kernels.forward)(f, p, tw);
            }
        } else {
            for ((f, p), tw) in [p0, p1, p2].into_iter().zip(PRIMES).zip(tw) {
                let mut rest = &mut *f;
                for &m in plan.nega() {
                    let x;
                    (x, rest) = rest.split_at_mut(m);
                    fold_nega(x, b, p);
                    (self.kernels.forward_nega)(x, p, tw);
                }
                fold_cyclic(rest, b, p);
                (self.kernels.forward)(rest, p, tw);
            }
        }
        let (p0, rest) = storage.split_at(width);
        let (p1, p2) = rest.split_at(width);
        Spectrum {
            plan,
            primes: [p0, p1, p2],
        }
    }

    #[cfg(test)]
    fn multiply(&mut self, a: &[u32], b: &[u32], fb: Option<Spectrum<'_>>) -> Vec<u32> {
        let mut out = vec![0; a.len() + b.len()];
        let len = self.multiply_add(a, b, &mut out, 0, fb);
        out.truncate(len);
        out
    }

    /// `a * b + out[..add_len]`, with the addend below `b`. The result is below `(a + 1) * b`
    /// and fits the same `a.len() + b.len()` digits as the product alone.
    fn multiply_add(
        &mut self,
        a: &[u32],
        b: &[u32],
        out: &mut [u32],
        add_len: usize,
        fb: Option<Spectrum<'_>>,
    ) -> usize {
        if a.is_empty() || b.is_empty() {
            return add_len;
        }
        if b == [1] && add_len == 0 {
            out[..a.len()].copy_from_slice(a);
            return a.len();
        }
        let len = a.len() + b.len();
        let out = &mut out[..len];
        if let &[a0] = a {
            let a0 = a0 as u64;
            carry(
                out,
                |i| (b.get(i).map_or(0, |&d| d as u64 * a0), 0),
                add_len,
            );
        } else if a.len().min(b.len()) < THRESHOLD {
            schoolbook_add(a, b, out, add_len);
        } else {
            let square = core::ptr::eq(a, b);
            let width = self.ntt_transform(a, b, square, len, fb);
            self.ntt_finish(width, out, add_len);
        }
        out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1)
    }

    /// In-place [`Self::multiply_add`] with `a` stored at `out[hi_offset..hi_offset + hi_len]`
    /// and the addend stored in `out[..add_len]`.
    fn multiply_add_inplace(
        &mut self,
        out: &mut [u32],
        hi_offset: usize,
        hi_len: usize,
        b: &[u32],
        add_len: usize,
        fb: Option<Spectrum<'_>>,
    ) -> usize {
        debug_assert!(add_len <= hi_offset);
        debug_assert!(hi_offset + hi_len <= out.len());
        if hi_len == 0 || b.is_empty() {
            return add_len;
        }
        if b == [1] && add_len == 0 {
            out.copy_within(hi_offset..hi_offset + hi_len, 0);
            return hi_len;
        }
        let len = hi_len + b.len();
        if hi_len == 1 {
            let a0 = out[hi_offset] as u64;
            let out = &mut out[..len];
            carry(
                out,
                |i| (b.get(i).map_or(0, |&d| d as u64 * a0), 0),
                add_len,
            );
            return out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
        }
        if hi_len < THRESHOLD {
            let mut a = [0u32; THRESHOLD];
            a[..hi_len].copy_from_slice(&out[hi_offset..hi_offset + hi_len]);
            let out = &mut out[..len];
            schoolbook_add(&a[..hi_len], b, out, add_len);
            return out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
        }
        if b.len() < THRESHOLD {
            // `hi` and `out` can overlap when `out[..len]` extends past `hi_offset`, so
            // stage `hi` into `self.residues` (`i32` holds every base-58^5 digit) while
            // writing `out[..len]`. In `convert`, `hi < b` so `hi_len <= b.len() < THRESHOLD`
            // takes the stack path above; this handles general callers cleanly without
            // allocating.
            let out = if hi_len <= self.residues.len() {
                let a_buf = &mut self.residues[..hi_len];
                for (dst, &src) in a_buf.iter_mut().zip(&out[hi_offset..hi_offset + hi_len]) {
                    *dst = src as i32;
                }
                let out = &mut out[..len];
                schoolbook_add_short_b(a_buf, b, out, add_len);
                out
            } else {
                let a = out[hi_offset..hi_offset + hi_len].to_vec();
                let out = &mut out[..len];
                schoolbook_add(&a, b, out, add_len);
                out
            };
            return out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
        }
        // NTT path: all three primes load `hi` into `residues` before `carry` writes `out`.
        let width = self.ntt_transform(&out[hi_offset..hi_offset + hi_len], b, false, len, fb);
        let out = &mut out[..len];
        self.ntt_finish(width, out, add_len);
        out.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1)
    }

    fn ntt_transform(
        &mut self,
        a: &[u32],
        b: &[u32],
        square: bool,
        len: usize,
        fb: Option<Spectrum<'_>>,
    ) -> usize {
        let ideal = Plan::for_points(len);
        let (plan, fb) = match fb {
            Some(spec) if len <= spec.plan.width() => {
                if spec.plan.k == 0
                    || (ideal.nega() == spec.plan.nega() && ideal.cyc <= spec.plan.cyc)
                {
                    (ideal, Some(spec))
                } else if 2 * spec.plan.width() < 3 * ideal.width()
                    && 3 * spec.plan.width() <= self.residues.len()
                    && spec.plan.max_piece() <= self.tmp.len()
                {
                    (spec.plan, Some(spec))
                } else {
                    (ideal, None)
                }
            }
            _ => (ideal, None),
        };
        let width = plan.width();
        let r = &mut self.residues[..3 * width];
        let tmp = &mut self.tmp[..plan.max_piece()];
        let tw = self.tw.first_chunk::<3>().expect("three transform primes");
        let (r1, rest) = r.split_at_mut(width);
        let (r2, r3) = rest.split_at_mut(width);
        for (j, ((r, p), tw)) in [r1, r2, r3].into_iter().zip(PRIMES).zip(tw).enumerate() {
            if plan.k == 0 {
                let n = plan.cyc;
                let f = fb.map(|spec| &spec.primes[j][..n]);
                if square && let Some(f) = f {
                    r.copy_from_slice(f);
                } else {
                    load(r, a);
                    (self.kernels.forward)(r, p, tw);
                }
                if square {
                    (self.kernels.square)(r, p);
                } else if let Some(f) = f {
                    (self.kernels.pointwise)(r, f, p);
                } else {
                    load(tmp, b);
                    (self.kernels.forward)(tmp, p, tw);
                    (self.kernels.pointwise)(r, tmp, p);
                }
                (self.kernels.inverse)(r, p, tw);
            } else {
                let mut rest = &mut *r;
                let mut offset = 0;
                for &m in plan.nega() {
                    let x;
                    (x, rest) = rest.split_at_mut(m);
                    let f = fb.map(|spec| {
                        if spec.plan.k == 0 {
                            &spec.primes[j][m..2 * m]
                        } else {
                            &spec.primes[j][offset..offset + m]
                        }
                    });
                    offset += m;
                    if square && let Some(f) = f {
                        x.copy_from_slice(f);
                    } else {
                        fold_nega(x, a, p);
                        (self.kernels.forward_nega)(x, p, tw);
                    }
                    if square {
                        (self.kernels.square)(x, p);
                    } else if let Some(f) = f {
                        (self.kernels.pointwise)(x, f, p);
                    } else {
                        let y = &mut tmp[..m];
                        fold_nega(y, b, p);
                        (self.kernels.forward_nega)(y, p, tw);
                        (self.kernels.pointwise)(x, y, p);
                    }
                    (self.kernels.inverse_nega)(x, p, tw);
                }
                let c = plan.cyc;
                let f = fb.map(|spec| {
                    if spec.plan.k == 0 {
                        &spec.primes[j][..c]
                    } else {
                        &spec.primes[j][offset..offset + c]
                    }
                });
                if square && let Some(f) = f {
                    rest.copy_from_slice(f);
                } else {
                    fold_cyclic(rest, a, p);
                    (self.kernels.forward)(rest, p, tw);
                }
                if square {
                    (self.kernels.square)(rest, p);
                } else if let Some(f) = f {
                    (self.kernels.pointwise)(rest, f, p);
                } else {
                    let y = &mut tmp[..c];
                    fold_cyclic(y, b, p);
                    (self.kernels.forward)(y, p, tw);
                    (self.kernels.pointwise)(rest, y, p);
                }
                (self.kernels.inverse)(rest, p, tw);
                match *plan.nega() {
                    [m] => (self.kernels.pair)(r, m, p),
                    ref nega => super::crt(r, nega, p, &self.kernels),
                }
            }
        }
        width
    }

    fn ntt_finish(&mut self, width: usize, out: &mut [u32], add_len: usize) {
        self.ntt_finish_policy(width, out, add_len, false);
    }

    // Fuse Garner reconstruction and the four carry chains once. Only the
    // final correction depends on the public policy.
    #[cfg_attr(feature = "__internals", inline(never))]
    fn ntt_finish_policy(&mut self, width: usize, out: &mut [u32], add_len: usize, ct: bool) {
        let len = out.len();
        let (r1, rest) = self.residues[..3 * width].split_at_mut(width);
        let (r2, r3) = rest.split_at_mut(width);
        let g = len.next_multiple_of(4);
        (self.kernels.garner)([&mut r1[..g], &mut r2[..g], &mut r3[..g]]);
        const Q1: u64 = PRIMES[0].q as u64;
        const Q12: u64 = Q1 * PRIMES[1].q as u64;
        const Q12_QUOT: u64 = Q12 / BASE as u64;
        const Q12_REM: u64 = Q12 % BASE as u64;
        const CARRY_BOUND: u64 = Q12_QUOT * PRIMES[2].q as u64 + 5 * PRIMES[2].q as u64;
        const LOW_MAX: u64 =
            (Q12 - 1) + Q12_REM * (PRIMES[2].q as u64 - 1) + CARRY_BOUND + (BASE as u64 - 1);
        const _: () = assert!(LOW_MAX < u64::MAX);
        const _: () =
            assert!(LOW_MAX / BASE as u64 + Q12_QUOT * (PRIMES[2].q as u64 - 1) <= CARRY_BOUND);
        let (r1, r2, r3) = (&r1[..len], &r2[..len], &r3[..len]);
        carry_policy(
            out,
            |i| {
                let v3 = r3[i] as u64;
                (
                    r1[i] as u64 + Q1 * r2[i] as u64 + Q12_REM * v3,
                    Q12_QUOT * v3,
                )
            },
            add_len,
            ct,
        );
    }
}

/// Schoolbook `a * b + out[..add_len]` with zero heap allocation when `min(a.len(), b.len()) < THRESHOLD`.
fn schoolbook_add(a: &[u32], b: &[u32], out: &mut [u32], add_len: usize) {
    debug_assert_eq!(out.len(), a.len() + b.len());
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    debug_assert!(short.len() < THRESHOLD);
    let len = out.len();
    if len <= 2 * THRESHOLD {
        let mut sums = [0u64; 2 * THRESHOLD];
        for (i, &s) in short.iter().enumerate() {
            for (acc, &l) in sums[i..].iter_mut().zip(long) {
                *acc += s as u64 * l as u64;
            }
        }
        let sums = &sums[..len];
        carry(out, |i| (sums[i], 0), add_len);
        return;
    }
    let mut c = 0u64;
    let mut tile = [0u64; SCHOOLBOOK_TILE];
    let mut base = 0;
    while base < len {
        let count = (len - base).min(SCHOOLBOOK_TILE);
        let buf = &mut tile[..count];
        buf.fill(0);
        let k_start = base.saturating_sub(long.len() - 1);
        let k_end = (base + count).min(short.len());
        for (k, &sk) in short[k_start..k_end].iter().enumerate() {
            let k = k + k_start;
            let j_start = base.saturating_sub(k);
            let j_end = (base + count - k).min(long.len());
            let dst_start = k + j_start - base;
            let sk = sk as u64;
            for (acc, &lj) in buf[dst_start..].iter_mut().zip(&long[j_start..j_end]) {
                *acc += sk * lj as u64;
            }
        }
        for (offset, &sum) in buf.iter().enumerate() {
            let i = base + offset;
            let add = if i < add_len { out[i] as u64 } else { 0 };
            let value = sum + c + add;
            out[i] = (value % BASE as u64) as u32;
            c = value / BASE as u64;
        }
        base += count;
    }
    debug_assert_eq!(c, 0);
}

/// Same as [`schoolbook_add`] for `a` staged in `i32` and `b.len() < THRESHOLD`.
fn schoolbook_add_short_b(a: &[i32], b: &[u32], out: &mut [u32], add_len: usize) {
    debug_assert_eq!(out.len(), a.len() + b.len());
    debug_assert!(b.len() < THRESHOLD);
    let len = out.len();
    let mut c = 0u64;
    let mut tile = [0u64; SCHOOLBOOK_TILE];
    let mut base = 0;
    while base < len {
        let count = (len - base).min(SCHOOLBOOK_TILE);
        let buf = &mut tile[..count];
        buf.fill(0);
        let k_start = base.saturating_sub(a.len() - 1);
        let k_end = (base + count).min(b.len());
        for (k, &bk) in b[k_start..k_end].iter().enumerate() {
            let k = k + k_start;
            let j_start = base.saturating_sub(k);
            let j_end = (base + count - k).min(a.len());
            let dst_start = k + j_start - base;
            let bk = bk as u64;
            for (acc, &aj) in buf[dst_start..].iter_mut().zip(&a[j_start..j_end]) {
                *acc += bk * aj as u64;
            }
        }
        for (offset, &sum) in buf.iter().enumerate() {
            let i = base + offset;
            let add = if i < add_len { out[i] as u64 } else { 0 };
            let value = sum + c + add;
            out[i] = (value % BASE as u64) as u32;
            c = value / BASE as u64;
        }
        base += count;
    }
    debug_assert_eq!(c, 0);
}

fn load(out: &mut [i32], digits: &[u32]) {
    const _: () = assert!(BASE < PRIMES[2].q as u32);
    let (head, tail) = out.split_at_mut(digits.len());
    for (to, &from) in head.iter_mut().zip(digits) {
        *to = from as i32; // BASE is below all three primes.
    }
    tail.fill(0);
}

/// Writes `digits(x) mod (x^d + 1)` into `dst` (`d = dst.len()`), in `(-p.q, p.q)`.
/// Callers pass operands shorter than `4 d`.
fn fold_nega(dst: &mut [i32], digits: &[u32], p: Prime) {
    const _: () = assert!(2 * (BASE as u64 - 1) < i32::MAX as u64);
    let d = dst.len();
    debug_assert!(digits.len() <= 4 * d);
    let (first, tail) = digits.split_at(digits.len().min(d));
    load(dst, first);
    if tail.is_empty() {
        return;
    }
    for (i, blk) in tail.chunks(d).enumerate() {
        if i % 2 == 0 {
            for (to, &from) in dst.iter_mut().zip(blk) {
                *to -= from as i32;
            }
        } else {
            for (to, &from) in dst.iter_mut().zip(blk) {
                *to += from as i32;
            }
        }
    }
    // Up to two blocks stay in [-(BASE - 1), BASE - 1] ⊂ (-q, q); more need reduction.
    if digits.len() > 2 * d {
        for to in dst.iter_mut() {
            *to = p.reduce(*to);
        }
    }
}

/// Writes `digits(x) mod (x^d - 1)` into `dst` (`d = dst.len()`), in `(-p.q, p.q)`.
fn fold_cyclic(dst: &mut [i32], digits: &[u32], p: Prime) {
    const _: () = assert!(3 * (BASE as u64 - 1) < i32::MAX as u64);
    const _: () = assert!((PRIMES[0].q / 2 + 32) as u64 + 2 * (BASE as u64 - 1) < i32::MAX as u64);
    let d = dst.len();
    let (first, tail) = digits.split_at(digits.len().min(d));
    load(dst, first);
    if tail.is_empty() {
        return;
    }
    if digits.len() <= 3 * d {
        for blk in tail.chunks(d) {
            for (to, &from) in dst.iter_mut().zip(blk) {
                *to += from as i32;
            }
        }
        for to in dst.iter_mut() {
            *to = p.reduce(*to);
        }
        return;
    }
    for group in tail.chunks(2 * d) {
        for to in dst.iter_mut() {
            *to = p.reduce(*to);
        }
        for blk in group.chunks(d) {
            for (to, &from) in dst.iter_mut().zip(blk) {
                *to += from as i32;
            }
        }
    }
    for to in dst.iter_mut() {
        *to = p.reduce(*to);
    }
}

// In the experimental Wasm build use one carry implementation for both
// public policies. This keeps dispatch outside the four inner chains.
#[inline(always)]
fn split_radix(value: u64) -> (u64, u32) {
    core::cfg_select! {
        all(target_arch = "wasm32", feature = "constant-time", feature = "__internals") => {
            crate::ct::split::<{ BASE as u64 }>(value)
        }
        _ => { (value / BASE as u64, (value % BASE as u64) as u32) }
    }
}

/// `out` = the coefficients `lo + BASE * hi` from `coef(i)` plus the first `add_len`
/// digits of `out`, in base `BASE`. The value must fit `out`.
fn carry(out: &mut [u32], coef: impl Fn(usize) -> (u64, u64), add_len: usize) {
    carry_policy(out, coef, add_len, false);
}

fn carry_policy(out: &mut [u32], coef: impl Fn(usize) -> (u64, u64), add_len: usize, ct: bool) {
    const K: usize = 4;
    let step = |digit: &mut u32, i: usize, carry: u64| {
        let add = if i < add_len { *digit as u64 } else { 0 };
        let (lo, hi) = coef(i);
        let value = lo + carry + add;
        let (q, r) = split_radix(value);
        *digit = r;
        q + hi
    };
    let s = out.len() / K;
    let mut carries = [0; K];
    let (quarters, _) = out.as_chunks_mut::<K>();
    let quarters = quarters.as_flattened_mut();
    let (ab, cd) = quarters.split_at_mut(quarters.len() / 2);
    let (a, b) = ab.split_at_mut(ab.len() / 2);
    let (c, d) = cd.split_at_mut(cd.len() / 2);
    for (j, (((a, b), c), d)) in a.iter_mut().zip(b).zip(c).zip(d).enumerate() {
        // Keep the four chains explicit: an inner reference iterator left them in memory.
        carries[0] = step(a, j, carries[0]);
        carries[1] = step(b, s + j, carries[1]);
        carries[2] = step(c, 2 * s + j, carries[2]);
        carries[3] = step(d, 3 * s + j, carries[3]);
    }
    for (i, digit) in (K * s..).zip(&mut out[K * s..]) {
        carries[K - 1] = step(digit, i, carries[K - 1]);
    }
    if ct {
        correct_quarters(out, carries);
        return;
    }
    debug_assert_eq!(carries[K - 1], 0);
    for (k, &c) in carries[..K - 1].iter().enumerate() {
        let mut carry = c;
        for digit in &mut out[(k + 1) * s..] {
            if carry == 0 {
                break;
            }
            let value = *digit as u64 + carry;
            *digit = (value % BASE as u64) as u32;
            carry = value / BASE as u64;
        }
        debug_assert_eq!(carry, 0);
    }
}

/// Fixed-work correction of independently carried quarters. If a quarter
/// represents R + c*BASE^m, adding the actual incoming carry to R produces
/// a corrected residue and one extra outgoing carry q. Forward c+q to the
/// next quarter. Unlike three overlapping suffix scans, each digit belongs
/// to exactly one correction pass. Quarter 0 has no incoming carry.
/// The `ntt_finish` bound and schoolbook bounds guarantee digit+carry fits u64.
/// After two divisions of any u64-sized incoming carry (plus digits < BASE),
/// the carry is at most `ceil(u64::MAX/BASE^2)` < BASE; subsequent steps need
/// only a comparison and subtraction. Empty/short quarters remain valid.
#[inline(always)]
fn correct_quarters(out: &mut [u32], carries: [u64; 4]) {
    const B: u64 = BASE as u64;
    const _: () = assert!(u64::MAX / B / B + 2 < B);
    let s = out.len() / 4;
    let mut incoming = carries[0];
    for (k, &base_carry) in carries.iter().enumerate().skip(1) {
        let end = if k == 3 { out.len() } else { (k + 1) * s };
        let digits = &mut out[k * s..end];
        let (head, tail) = digits.split_at_mut(digits.len().min(2));
        for digit in head {
            let v = u64::from(*digit).wrapping_add(incoming);
            (incoming, *digit) = split_radix(v);
        }
        for digit in tail {
            (*digit, incoming) = correct_digit(*digit, incoming);
        }
        incoming = base_carry.wrapping_add(incoming);
    }
    // The whole value fits out by the caller contract, hence incoming = 0.
}

/// Both operands are normalized, so their sum is strictly below 2*BASE.
#[inline(always)]
fn correct_digit(digit: u32, incoming: u64) -> (u32, u64) {
    let v = u64::from(digit).wrapping_add(incoming);
    let carry = u64::from(v >= BASE as u64);
    (
        v.wrapping_sub(carry.wrapping_mul(BASE as u64)) as u32,
        carry,
    )
}

#[cfg(kani)]
#[kani::proof]
fn ct_radix_digit() {
    let digit: u32 = kani::any();
    let incoming: u64 = kani::any();
    kani::assume(digit < BASE && incoming < BASE as u64);
    let (out, carry) = correct_digit(digit, incoming);
    assert!(out < BASE && carry <= 1);
    assert_eq!(out as u64 + carry * BASE as u64, digit as u64 + incoming);
}

/// Warm comparison plan for radix NTT multiplication, with identical transform
/// dimensions and no allocation during run. Only the carry policy differs.
#[cfg(feature = "__internals")]
pub struct RadixCarryBench {
    tables: Tables,
    kernels: Kernels,
    residues: Vec<i32>,
    tmp: Vec<i32>,
    len: usize,
}

#[cfg(feature = "__internals")]
impl RadixCarryBench {
    /// Construct a plan for a fixed public output digit count.
    #[must_use]
    pub fn new(len: usize, portable: bool) -> Self {
        assert!((8..=1 << MAX_LOG).contains(&len));
        let plan = Plan::for_points(len);
        Self {
            tables: Tables::new(len.next_power_of_two().ilog2().max(5)),
            kernels: if portable {
                Kernels::portable()
            } else {
                Kernels::best()
            },
            residues: vec![0; 3 * plan.width()],
            tmp: vec![0; plan.max_piece()],
            len,
        }
    }

    /// Capture a real inverse transform before the destructive Garner pass.
    pub fn prepare_finish(&mut self, a: &[u32], b: &[u32]) -> &[i32] {
        assert_eq!(a.len() + b.len(), self.len);
        let mut ar = Arithmetic {
            kernels: self.kernels,
            tw: &self.tables.tw,
            residues: &mut self.residues,
            tmp: &mut self.tmp,
        };
        let width = ar.ntt_transform(a, b, false, self.len, None);
        &self.residues[..3 * width]
    }

    /// Consume a fresh copy of `prepare_finish`'s three residue planes.
    pub fn finish_only<const CT: bool>(&mut self, residues: &mut [i32], out: &mut [u32]) {
        assert_eq!(out.len(), self.len);
        assert_eq!(residues.len(), self.residues.len());
        let width = residues.len() / 3;
        Arithmetic {
            kernels: self.kernels,
            tw: &self.tables.tw,
            residues,
            tmp: &mut self.tmp,
        }
        .ntt_finish_policy(width, out, 0, CT);
    }

    /// Multiply untrimmed base-58^5 operands. All digits must be below BASE;
    /// `out.len()` must equal `a.len()+b.len()`. This is a benchmark hook, not
    /// an audited constant-time API.
    pub fn run<const CT: bool>(&mut self, out: &mut [u32], a: &[u32], b: &[u32]) {
        self.run_policy(out, a, b, CT);
    }

    #[inline(never)]
    fn run_policy(&mut self, out: &mut [u32], a: &[u32], b: &[u32], ct: bool) {
        assert_eq!(out.len(), self.len);
        assert_eq!(a.len() + b.len(), self.len);
        let mut ar = Arithmetic {
            kernels: self.kernels,
            tw: &self.tables.tw,
            residues: &mut self.residues,
            tmp: &mut self.tmp,
        };
        let width = ar.ntt_transform(a, b, false, self.len, None);
        ar.ntt_finish_policy(width, out, 0, ct);
    }
}

/// Benchmark the carry pass alone, with a public number of coefficients.
/// Coefficients must satisfy the schoolbook/CRT carry contract and fit out.
#[cfg(feature = "__internals")]
pub fn radix_carry_bench<const CT: bool>(out: &mut [u32], coef: &[(u64, u64)]) {
    radix_carry_bench_impl(out, coef, CT);
}

#[cfg(feature = "__internals")]
#[inline(never)]
fn radix_carry_bench_impl(out: &mut [u32], coef: &[(u64, u64)], ct: bool) {
    assert_eq!(out.len(), coef.len());
    carry_policy(out, |i| coef[i], 0, ct);
}

fn leaf(bytes: &[u8]) -> Vec<u32> {
    let (_, bytes) = crate::encode::split_zeros(bytes);
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0; power_capacity(bytes.len())];
    let len = leaf_into(bytes, &mut out);
    out.truncate(len);
    out
}

/// Converts a 64-byte big-endian block to trimmed base-58^5 digits using the fixed-64B
/// base-58^4 SIMD matrix kernel, then repacking every 5 base-58^4 columns (20 base-58
/// digits) into 4 base-58^5 digits with 3 independent 32-bit constant divisions per group.
fn leaf_64_into(x: &[u8; 64], out: &mut [u32]) -> usize {
    const B1: u32 = 58;
    const B2: u32 = 58 * 58;
    const B3: u32 = 58 * 58 * 58;
    const B4: u32 = 58 * 58 * 58 * 58;
    let c = crate::encode::matrix::fixed::columns_64(x);
    let mut d = [0u32; 18];
    for g in 0..4 {
        let c0 = c[5 * g];
        let c1 = c[5 * g + 1];
        let c2 = c[5 * g + 2];
        let c3 = c[5 * g + 3];
        let c4 = c[5 * g + 4];
        let q1 = c1 / B1;
        let r1 = c1 - q1 * B1;
        let q2 = c2 / B2;
        let r2 = c2 - q2 * B2;
        let q3 = c3 / B3;
        let r3 = c3 - q3 * B3;
        d[4 * g] = c0 + r1 * B4;
        d[4 * g + 1] = q1 + r2 * B3;
        d[4 * g + 2] = q2 + r3 * B2;
        d[4 * g + 3] = q3 + c4 * B1;
    }
    let c20 = c[20];
    let c21 = c[21];
    let q21 = c21 / B1;
    let r21 = c21 - q21 * B1;
    d[16] = c20 + r21 * B4;
    d[17] = q21;
    let len = d.iter().rposition(|&v| v != 0).map_or(0, |i| i + 1);
    out[..len].copy_from_slice(&d[..len]);
    len
}

/// Converts big-endian `bytes` to trimmed base-58^5 digits in `out`.
fn leaf_into(bytes: &[u8], out: &mut [u32]) -> usize {
    let mut buf;
    let block = if let Ok(block) = <&[u8; 64]>::try_from(bytes) {
        block
    } else {
        let (_, bytes) = crate::encode::split_zeros(bytes);
        if bytes.is_empty() {
            return 0;
        }
        if bytes.len() <= 8 {
            let mut v = bytes.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64);
            let mut len = 0;
            while v != 0 {
                out[len] = (v % BASE as u64) as u32;
                len += 1;
                v /= BASE as u64;
            }
            return len;
        }
        if bytes.len() > 64 {
            return leaf_scalar_into(bytes, out);
        }
        buf = [0u8; 64];
        buf[64 - bytes.len()..].copy_from_slice(bytes);
        &buf
    };
    leaf_64_into(block, out)
}

/// Horner in groups of four bytes. A digit times 2^32 plus its carry is below 2^62.
fn leaf_scalar_into(bytes: &[u8], out: &mut [u32]) -> usize {
    let (_, bytes) = crate::encode::split_zeros(bytes);
    if bytes.is_empty() {
        return 0;
    }
    let mut len = 0;
    let mut feed = |value: u64, bits: u32| {
        let mut carry = value;
        for d in &mut out[..len] {
            let v = ((*d as u64) << bits) + carry;
            *d = (v % BASE as u64) as u32;
            carry = v / BASE as u64;
        }
        while carry != 0 {
            out[len] = (carry % BASE as u64) as u32;
            len += 1;
            carry /= BASE as u64;
        }
    };
    let (chunks, rem) = bytes.as_chunks::<4>();
    for chunk in chunks {
        feed(u32::from_be_bytes(*chunk) as u64, 32);
    }
    if !rem.is_empty() {
        let value = rem.iter().fold(0u64, |c, &b| (c << 8) | b as u64);
        feed(value, 8 * rem.len() as u32);
    }
    len
}

fn inplace_capacity(leaf_cap: usize, powers: &[Power<'_, '_>]) -> usize {
    powers
        .iter()
        .fold(leaf_cap, |cap, p| (2 * cap).max(2 * p.digits.len()))
}

fn convert(
    x: &[u8],
    powers: &[Power<'_, '_>],
    leaf_cap: usize,
    arithmetic: &mut Arithmetic<'_, '_>,
    out: &mut [u32],
) -> usize {
    let Some((p, smaller)) = powers.split_last() else {
        return leaf_into(x, out);
    };
    if x.len() <= p.bytes {
        return convert(x, smaller, leaf_cap, arithmetic, out);
    }
    let (hi, lo) = x.split_at(x.len() - p.bytes);
    // Place `lo` in `out[..half]` and `hi` in `out[half..]` so both children share
    // `out` with no separate scratch buffer.
    let half = inplace_capacity(leaf_cap, smaller);
    let (lo_buf, hi_buf) = out.split_at_mut(half);
    let hi_len = convert(hi, smaller, leaf_cap, arithmetic, hi_buf);
    let lo_len = convert(lo, smaller, leaf_cap, arithmetic, lo_buf);
    arithmetic.multiply_add_inplace(out, half, hi_len, p.digits, lo_len, p.spectrum)
}

#[inline(always)]
fn five_digits(digit: u32) -> [u8; 5] {
    debug_assert!(digit < BASE);
    let hi = digit / (58 * 58 * 58);
    let lo = digit % (58 * 58 * 58);
    let [a, b] = crate::encode::matrix::CHAR_PAIRS[hi as usize];
    let [c, d] = crate::encode::matrix::CHAR_PAIRS[(lo / 58) as usize];
    [a, b, c, d, ALPHABET[(lo % 58) as usize]]
}

fn write(zeros: usize, digits: &[u32], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    let Some((&head, rest)) = digits.split_last() else {
        let out = output.get_mut(..zeros).ok_or(BufferTooSmall)?;
        if zeros != 0 {
            out.fill(b'1');
        }
        return Ok(zeros);
    };
    let head_chars = five_digits(head);
    let skip = head_chars.iter().take_while(|&&c| c == b'1').count();
    let head_len = 5 - skip;
    let len = zeros + head_len + 5 * rest.len();
    let out = output.get_mut(..len).ok_or(BufferTooSmall)?;
    let (prefix, body) = out.split_at_mut(zeros + head_len);
    if zeros != 0 {
        prefix[..zeros].fill(b'1');
    }
    prefix[zeros..].copy_from_slice(&head_chars[skip..]);
    for (dst, &digit) in body
        .as_chunks_mut::<5>()
        .0
        .iter_mut()
        .zip(rest.iter().rev())
    {
        *dst = five_digits(digit);
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use malachite_base::num::conversion::traits::{Digits, PowerOf2Digits};
    use malachite_nz::natural::Natural;
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    fn multiply_add(
        arithmetic: &mut Arithmetic<'_, '_>,
        a: &[u32],
        b: &[u32],
        add: &[u32],
        fb: Option<Spectrum<'_>>,
    ) -> Vec<u32> {
        let mut out = vec![u32::MAX; a.len() + b.len()];
        out[..add.len()].copy_from_slice(add);
        let len = arithmetic.multiply_add(a, b, &mut out, add.len(), fb);
        out.truncate(len);
        out
    }

    fn oracle(input: &[u8]) -> Vec<u8> {
        let (zeros, x) = crate::encode::split_zeros(input);
        let n = Natural::from_power_of_2_digits_desc(8, x.iter().copied()).unwrap();
        let digits: Vec<u8> = n.to_digits_desc(&58);
        core::iter::repeat_n(b'1', zeros)
            .chain(digits.iter().map(|&d| ALPHABET[d as usize]))
            .collect()
    }

    fn check(input: &[u8], want: &[u8], kernels: Kernels, buffers: bool) {
        let (zeros, x) = crate::encode::split_zeros(input);
        let mut out = vec![0xa5; want.len() + 32];
        let n = encode_with(zeros, x, &mut out[8..], kernels)
            .unwrap()
            .unwrap();
        assert_eq!(n, want.len());
        assert_eq!(&out[8..8 + n], want);
        assert!(out[..8].iter().chain(&out[8 + n..]).all(|&c| c == 0xa5));
        if buffers {
            let mut exact = vec![0xa5; want.len()];
            assert_eq!(
                encode_with(zeros, x, &mut exact, kernels),
                Some(Ok(want.len()))
            );
            assert_eq!(exact, want);
            if !want.is_empty() {
                assert_eq!(
                    encode_with(zeros, x, &mut exact[..want.len() - 1], kernels),
                    Some(Err(BufferTooSmall))
                );
            }
        }
    }

    #[test]
    fn sizes_and_coefficient_bound() {
        assert_eq!(try_encode(0, &[], &mut []), None);
        assert_eq!(encode_with(0, &[], &mut [], Kernels::best()), Some(Ok(0)));
        assert!(layout(usize::MAX).is_none());
        assert!(layout((1 << MAX_LOG) * 4 + 1).is_none());
        for bytes in [0, 1, 31, 32, 33, 63, 64, 65, 4096, 1 << 20, 1 << 24] {
            if let Some((unit, levels, points)) = layout(bytes) {
                assert!(unit <= LEAF_BYTES);
                assert!(points.is_power_of_two() && points <= 1 << MAX_LOG);
                assert!(levels == 0 || unit << levels >= bytes);
            }
        }
        assert!(MAX_COEFFICIENT < PRIMES[0].q as u128 * PRIMES[1].q as u128 * PRIMES[2].q as u128);
    }

    #[test]
    fn leaf_64_matches_scalar() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5806_0064);
        let check_leaf = |data: &[u8]| {
            let cap = power_capacity(data.len());
            let mut got = vec![0xA5A5_A5A5; cap + 2];
            let mut want = vec![0xA5A5_A5A5; cap + 2];
            let gl = leaf_into(data, &mut got[1..1 + cap]);
            let wl = leaf_scalar_into(data, &mut want[1..1 + cap]);
            assert_eq!(gl, wl, "len {}", data.len());
            assert_eq!(&got[1..1 + gl], &want[1..1 + wl], "len {}", data.len());
            assert_eq!(got[0], 0xA5A5_A5A5);
            assert_eq!(got[1 + cap], 0xA5A5_A5A5);
        };
        for len in 0..=65 {
            let mut random = vec![0u8; len];
            rng.fill_bytes(&mut random);
            check_leaf(&random);
            check_leaf(&vec![0xFF; len]);
            check_leaf(&vec![0x00; len]);
            if len > 0 {
                let mut high = vec![0u8; len];
                high[0] = 1;
                check_leaf(&high);
                let mut low = vec![0u8; len];
                low[len - 1] = 1;
                check_leaf(&low);
                let mut leading_zero = random.clone();
                leading_zero[0] = 0;
                check_leaf(&leading_zero);
            }
        }
        // Carry-split fallback inputs for 64 bytes.
        for block in crate::encode::matrix::fixed::split_fallbacks(&mut rng, 4, 20) {
            check_leaf(&block);
        }
    }

    #[test]
    fn quarter_carries_match_serial_with_addends_and_tails() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5817);
        for len in 0usize..=65 {
            for pattern in 0..3 {
                let coefficients: Vec<u64> = (0..len)
                    .map(|i| {
                        if len <= 4 {
                            u64::from(BASE / 2 - 1)
                        } else if i >= len.saturating_sub(4) {
                            0
                        } else if pattern == 0 {
                            MAX_SCHOOLBOOK
                        } else {
                            rng.next_u64() % (MAX_SCHOOLBOOK + 1)
                        }
                    })
                    .collect();
                let digits: Vec<u32> = (0..len)
                    .map(|i| {
                        if len <= 4 {
                            BASE / 2 - 1
                        } else if i >= len.saturating_sub(4) {
                            0
                        } else if pattern == 2 {
                            rng.next_u32() % BASE
                        } else {
                            BASE - 1
                        }
                    })
                    .collect();
                for add_len in 0..=len {
                    let mut expected = Vec::with_capacity(len);
                    let mut c = 0;
                    for i in 0..len {
                        let value = coefficients[i]
                            + c
                            + if i < add_len { u64::from(digits[i]) } else { 0 };
                        expected.push((value % u64::from(BASE)) as u32);
                        c = value / u64::from(BASE);
                    }
                    assert_eq!(c, 0);
                    let mut guarded = vec![0xa5a5_a5a5; len + 2];
                    guarded[1..1 + len].copy_from_slice(&digits);
                    carry(&mut guarded[1..1 + len], |i| (coefficients[i], 0), add_len);
                    assert_eq!(&guarded[1..1 + len], expected, "len {len}, add {add_len}");
                    assert_eq!((guarded[0], guarded[len + 1]), (0xa5a5_a5a5, 0xa5a5_a5a5));
                    guarded[1..1 + len].copy_from_slice(&digits);
                    carry_policy(
                        &mut guarded[1..1 + len],
                        |i| (coefficients[i], 0),
                        add_len,
                        true,
                    );
                    assert_eq!(
                        &guarded[1..1 + len],
                        expected,
                        "CT len {len}, add {add_len}"
                    );
                    assert_eq!((guarded[0], guarded[len + 1]), (0xa5a5_a5a5, 0xa5a5_a5a5));
                }
            }
        }
    }

    #[test]
    fn quarter_carries_reach_nonzero_tails_and_cross_quarters() {
        for len in 5..=7 {
            let mut coefficients = vec![1; len];
            coefficients[..3].fill(0);
            coefficients[3] = u64::from(BASE);
            let mut digits = vec![1; len];
            digits[..4].fill(0);
            carry(&mut digits, |i| (coefficients[i], 0), len);
            assert_eq!(&digits[..4], &[0; 4]);
            assert_eq!(digits[4], 3);
            assert!(digits[5..].iter().all(|&d| d == 2));
        }
        let mut coefficients = [u64::from(BASE - 1); 17];
        coefficients[..3].fill(0);
        coefficients[3] = u64::from(BASE);
        coefficients[16] = 0;
        let mut digits = [0; 17];
        carry(&mut digits, |i| (coefficients[i], 0), 0);
        assert_eq!(&digits[..16], &[0; 16]);
        assert_eq!(digits[16], 1);
        let mut ct = [0; 17];
        carry_policy(&mut ct, |i| (coefficients[i], 0), 0, true);
        assert_eq!(ct, digits);
    }

    #[test]
    fn fixed_work_radix_carry_large_incoming() {
        // Force a carry > BASE^2 across a quarter boundary; the third
        // correction uses one-bit carry. Top zero digits absorb all carry.
        let b = u64::from(BASE);
        for n in [12, 13, 16, 17, 33, 65, 1025] {
            let mut coef = vec![(b - 1, 0); n];
            coef[n / 4 - 1] = (b - 1, b * b + 1);
            coef[n - 3..].fill((0, 0));
            let mut original = vec![0; n];
            let mut ct = vec![0; n];
            carry(&mut original, |i| coef[i], 0);
            carry_policy(&mut ct, |i| coef[i], 0, true);
            assert_eq!(ct, original, "n={n}");
        }
    }

    #[test]
    fn selection_preserves_fallback_and_short_buffers() {
        let minimum = dispatch::min_bytes();
        for bytes in [
            768, 769, 1152, 2304, 3072, 3073, 4096, 4097, 4353, 5120, 6144, 8192, 8705, 10_240,
            12_288, 16_384, 17_409, 24_576, 27_648, 27_649, 32_768, 36_864, 49_152, 65_536, 69_633,
            98_304, 107_972, 147_456, 196_608, 262_143, 393_216, 557_057, 786_432, 1_048_575,
            1_048_576,
        ] {
            assert!(layout(bytes).is_some(), "{bytes} bytes");
            let selected = dispatch::supported() && bytes > minimum;
            assert_eq!(
                try_encode(0, &vec![255; bytes], &mut []),
                selected.then_some(Err(BufferTooSmall)),
                "{bytes} bytes"
            );
        }
        assert!(!dispatch::preferred_with(usize::MAX, minimum));
    }

    #[test]
    fn x86_policy_enforces_minimum_size_and_limit() {
        assert_eq!(dispatch::x86_min_bytes(true), MIN_BYTES);
        assert_eq!(dispatch::x86_min_bytes(false), 16 << 10);
        let policy = |bytes| dispatch::preferred_with(bytes, dispatch::x86_min_bytes(false));
        assert!(!policy(16 << 10));
        assert!(policy((16 << 10) + 1));
        assert!(policy(24 << 10));
        assert!(policy(32 << 10));
        assert!(policy(36 << 10));
        assert!(policy(48 << 10));
        assert!(policy(64 << 10));
        assert!(policy(144 << 10));
        assert!(!policy(usize::MAX));
    }

    #[test]
    fn selected_radix_matches_division_tree() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5802);
        for size in [24 << 10, 32 << 10, 36 << 10, 48 << 10, 144 << 10] {
            if !dispatch::supported() || !dispatch::preferred(size) {
                continue;
            }
            let mut input = vec![0u8; size];
            rng.fill_bytes(&mut input);
            input[0] |= 1;
            let mut want = vec![0; crate::encode::max_encoded_len(input.len())];
            let n = super::super::internals::owned::encode_ntt(&input, &mut want).unwrap();
            let mut actual = vec![0; want.len()];
            assert_eq!(try_encode(0, &input, &mut actual), Some(Ok(n)));
            assert_eq!(&actual[..n], &want[..n], "{size} bytes");
        }
    }

    #[test]
    fn products_match_natural() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5803);
        for kernels in [Kernels::best(), Kernels::portable()] {
            let tables = Tables::new(11);
            let mut work = vec![0; 4 << 11];
            let (residues, tmp) = work.split_at_mut(3 << 11);
            let mut arithmetic = Arithmetic {
                kernels,
                tw: &tables.tw,
                residues,
                tmp,
            };
            // Covers cyclic, 1-negacyclic, and 2-negacyclic plans, plus mismatched
            // `a.len() < b.len()` shapes that exercise cyclic-prefix reuse, cyclic
            // spectra serving piece plans, piece-plan reuse, and uncached fallback.
            for (n, m) in [
                1, 63, 64, 65, 95, 96, 97, 127, 128, 129, 160, 192, 200, 224, 225, 255, 256, 257,
                320, 384, 400, 448, 449, 511,
            ]
            .map(|n| (n, n + 1))
            .into_iter()
            .chain([
                (64, 129),
                (96, 257),
                (64, 300),
                (150, 300),
                (210, 300),
                (128, 450),
                (200, 450),
                (300, 450),
                (40, 520),
                (300, 520),
                (500, 520),
            ]) {
                for maximum in [false, true] {
                    let a: Vec<u32> = (0..n)
                        .map(|_| {
                            if maximum {
                                BASE - 1
                            } else {
                                rng.next_u32() % BASE
                            }
                        })
                        .collect();
                    let b: Vec<u32> = (0..m)
                        .map(|_| {
                            if maximum {
                                BASE - 1
                            } else {
                                (rng.next_u32() % BASE) | 1
                            }
                        })
                        .collect();
                    let value =
                        |d: &[u32]| Natural::from_digits_asc(&BASE, d.iter().copied()).unwrap();
                    let want: Vec<u32> = (&value(&a) * &value(&b)).to_digits_asc(&BASE);
                    assert_eq!(arithmetic.multiply(&a, &b, None), want, "length {n}x{m}");
                    let mut spectrum = vec![0; 3 * Plan::for_points(2 * b.len()).width()];
                    let fb = arithmetic.prepare(&b, &mut spectrum);
                    assert_eq!(
                        arithmetic.multiply(&a, &b, Some(fb)),
                        want,
                        "prepared length {n}x{m}"
                    );
                    let square: Vec<u32> = (&value(&b) * &value(&b)).to_digits_asc(&BASE);
                    assert_eq!(
                        arithmetic.multiply(&b, &b, Some(fb)),
                        square,
                        "square length {m}"
                    );
                    let add: Vec<u32> = (value(&b) - Natural::from(1u8)).to_digits_asc(&BASE);
                    let sum: Vec<u32> =
                        (&value(&a) * &value(&b) + value(&add)).to_digits_asc(&BASE);
                    assert_eq!(multiply_add(&mut arithmetic, &a, &b, &add, Some(fb)), sum);
                    let one_sum: Vec<u32> = (value(&b) + value(&add)).to_digits_asc(&BASE);
                    assert_eq!(
                        multiply_add(&mut arithmetic, &[1], &b, &add, Some(fb)),
                        one_sum
                    );
                    let max_digit = [BASE - 1];
                    let single_sum: Vec<u32> =
                        (&value(&max_digit) * &value(&b) + value(&add)).to_digits_asc(&BASE);
                    assert_eq!(
                        multiply_add(&mut arithmetic, &max_digit, &b, &add, Some(fb)),
                        single_sum
                    );
                    assert_eq!(multiply_add(&mut arithmetic, &[], &b, &add, Some(fb)), add);
                }
            }
        }
    }

    #[test]
    fn sparse_unbalanced_schoolbook_and_inplace_match_natural() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5806);
        let tables = Tables::new(11);
        let mut work = vec![0; 4 << 11];
        let (residues, tmp) = work.split_at_mut(3 << 11);
        let mut arithmetic = Arithmetic {
            kernels: Kernels::best(),
            tw: &tables.tw,
            residues,
            tmp,
        };
        let value = |d: &[u32]| Natural::from_digits_asc(&BASE, d.iter().copied()).unwrap();
        for b_len in [1, 16, 31, 32, 64, 65, 128, 257, 600] {
            for a_len in [0, 1, 2, 3, 15, 31, 32, 48] {
                if a_len >= THRESHOLD && b_len >= THRESHOLD && a_len + b_len > 1 << 11 {
                    continue;
                }
                for maximum in [false, true] {
                    let a: Vec<u32> = (0..a_len)
                        .map(|_| {
                            if maximum {
                                BASE - 1
                            } else {
                                rng.next_u32() % BASE
                            }
                        })
                        .collect();
                    let b: Vec<u32> = (0..b_len)
                        .map(|_| {
                            if maximum {
                                BASE - 1
                            } else {
                                (rng.next_u32() % BASE) | 1
                            }
                        })
                        .collect();
                    let add: Vec<u32> = if b.is_empty() || (b.len() == 1 && b[0] <= 1) {
                        Vec::new()
                    } else {
                        (value(&b) - Natural::from(1u8)).to_digits_asc(&BASE)
                    };
                    let want: Vec<u32> =
                        (&value(&a) * &value(&b) + value(&add)).to_digits_asc(&BASE);
                    assert_eq!(
                        multiply_add(&mut arithmetic, &a, &b, &add, None),
                        want,
                        "separate a={a_len} b={b_len} max={maximum}"
                    );
                    for extra_half in [0, 7] {
                        let half = add.len().max(a_len) + extra_half;
                        let total = (half + a_len).max(a_len + b_len) + 4;
                        let mut buf = vec![0xa5a5_a5a5; total];
                        buf[..add.len()].copy_from_slice(&add);
                        buf[half..half + a_len].copy_from_slice(&a);
                        let len = arithmetic.multiply_add_inplace(
                            &mut buf,
                            half,
                            a_len,
                            &b,
                            add.len(),
                            None,
                        );
                        assert_eq!(
                            &buf[..len],
                            want,
                            "inplace a={a_len} b={b_len} half={half} max={maximum}"
                        );
                    }
                    if a_len > 0 {
                        let half = a_len + 3;
                        let mut buf = vec![0xa5a5_a5a5; half + a_len + 2];
                        buf[half..half + a_len].copy_from_slice(&a);
                        let len =
                            arithmetic.multiply_add_inplace(&mut buf, half, a_len, &[1], 0, None);
                        assert_eq!(&buf[..len], &a[..], "inplace unit b a={a_len}");
                    }
                }
            }
        }
    }

    #[test]
    fn inplace_digit_capacity_and_edge_patterns() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5807);
        let lengths = [
            1, 32, 33, 63, 64, 65, 96, 127, 128, 129, 192, 255, 256, 257, 384, 511, 512, 513, 768,
            1023, 1024, 1025, 1536, 2048, 3072, 3073, 4095, 4096, 4097, 6144, 8192, 12_288, 16_384,
            32_768, 32_769,
        ];
        for len in lengths {
            let (unit, levels, _) = layout(len).unwrap();
            if levels > 0 {
                let leaf_cap = power_capacity(unit);
                let mut cap = leaf_cap;
                for i in 0..levels {
                    let p_cap = power_capacity(unit << i);
                    assert!(
                        cap >= p_cap,
                        "len {len} level {i}: child cap {cap} < power cap {p_cap}"
                    );
                    cap = (2 * cap).max(2 * p_cap);
                }
            }
            let all_ff = vec![0xff; len];
            let mut sparse = vec![0u8; len];
            sparse[0] = 1;
            if len > 1 {
                sparse[len - 1] = 1;
            }
            let mut top_only = vec![0u8; len];
            top_only[0] = 0x80;
            let mut random = vec![0u8; len];
            rng.fill_bytes(&mut random);
            random[0] |= 1;
            for data in [all_ff, sparse, top_only, random] {
                let want = oracle(&data);
                check(&data, &want, Kernels::best(), len <= 4097);
            }
        }
    }

    #[test]
    fn fold_cyclic_and_nega_match_exact_reduction() {
        use crate::ntt::tables::tests::modq;
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5808);
        let d = 64;
        for len in [1, d, d + 1, 2 * d, 2 * d + 1, 3 * d, 3 * d + 1, 4 * d] {
            let max_digits = vec![BASE - 1; len];
            let rand_digits: Vec<u32> = (0..len).map(|_| rng.next_u32() % BASE).collect();
            for digits in [&max_digits, &rand_digits] {
                let mut exact = vec![0i64; d];
                for (i, &v) in digits.iter().enumerate() {
                    let sign = if (i / d) % 2 == 0 { 1 } else { -1 };
                    exact[i % d] += sign * v as i64;
                }
                for p in &PRIMES {
                    let mut got = vec![0; d];
                    fold_nega(&mut got, digits, *p);
                    for (i, (&g, &w)) in got.iter().zip(&exact).enumerate() {
                        assert!(g.abs() < p.q, "nega len {len}, i {i}: {g}");
                        assert_eq!(modq(g as i128, p.q), modq(w as i128, p.q));
                    }
                }
            }
        }
        for len in [1, d, 2 * d, 3 * d, 3 * d + 1, 10 * d + 17, 500 * d + 3] {
            let max_digits = vec![BASE - 1; len];
            let rand_digits: Vec<u32> = (0..len).map(|_| rng.next_u32() % BASE).collect();
            for digits in [&max_digits, &rand_digits] {
                let mut exact = vec![0u64; d];
                for (i, &v) in digits.iter().enumerate() {
                    exact[i % d] += v as u64;
                }
                for p in &PRIMES {
                    let mut got = vec![0; d];
                    fold_cyclic(&mut got, digits, *p);
                    for (i, (&g, &w)) in got.iter().zip(&exact).enumerate() {
                        assert!(g.abs() < p.q, "cyclic len {len}, i {i}: {g}");
                        assert_eq!(modq(g as i128, p.q), w % p.q as u64, "len {len}, i {i}");
                    }
                }
            }
        }
    }

    #[test]
    fn small_inputs_match_bs58() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5804);
        for len in (0..100).chain([
            127, 128, 129, 255, 256, 257, 511, 512, 513, 1023, 1024, 2049, 4096, 8193,
        ]) {
            let mut random = vec![0; len];
            rng.fill_bytes(&mut random);
            let mut sparse = vec![0; len];
            if len != 0 {
                sparse[0] = 1;
                sparse[len - 1] = 1;
            }
            for data in [random, sparse, vec![255; len], vec![0; len]] {
                let want = bs58::encode(&data).into_vec();
                check(&data, &want, Kernels::best(), true);
            }
        }
    }

    #[test]
    fn non_power_of_two_and_plan_transitions_match_malachite() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5809);
        for len in [
            4_353, 8_705, 12_288, 16_384, 17_409, 24_576, 35_000, 36_864, 49_152, 57_344, 69_633,
            98_304, 107_972, 147_456, 196_608, 229_376, 393_216,
        ] {
            let mut random = vec![0; len + 5];
            rng.fill_bytes(&mut random[5..]);
            random[5] |= 1;
            let want = oracle(&random);
            check(&random, &want, Kernels::best(), len <= 69_633);
            if len <= 69_633 {
                check(&random, &want, Kernels::portable(), true);
            }
            if matches!(len, 24_576 | 36_864 | 49_152 | 57_344 | 147_456) {
                let all_max = vec![255; len];
                check(&all_max, &oracle(&all_max), Kernels::best(), false);
                let mut sparse = vec![0; len];
                sparse[0] = 1;
                sparse[len / 3] = 0x80;
                sparse[len - 1] = 1;
                check(&sparse, &oracle(&sparse), Kernels::best(), false);
            }
        }
    }

    #[test]
    fn large_inputs_match_malachite() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(5805);
        for len in [
            16_383, 16_384, 16_385, 32_767, 32_768, 32_769, 65_535, 65_536, 65_537, 262_144,
            1_048_576,
        ] {
            let mut data = vec![0; len + 7];
            rng.fill_bytes(&mut data[7..]);
            data[7] |= 1;
            let want = oracle(&data);
            check(&data, &want, Kernels::best(), len <= 65_537);
            if len <= 65_537 {
                check(&data, &want, Kernels::portable(), true);
            }
        }
        for pattern in 0..3 {
            let mut data = vec![255; 1_048_576];
            if pattern == 1 {
                data.fill(0);
                data[0] = 1;
                data[1_048_575] = 1;
            } else if pattern == 2 {
                data[100_000..400_000].fill(0);
                data[600_000..900_000].fill(1);
            }
            check(&data, &oracle(&data), Kernels::best(), false);
        }
    }
}
