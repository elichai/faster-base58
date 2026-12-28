//! Stack-only divide-and-conquer encoding in base 58^4 for medium inputs.
//!
//! Splits the input into fixed 64-byte leaves converted by [`super::matrix::fixed::columns_64`],
//! merges up to 512-byte blocks with a binary tree using compile-time powers `256^(64 * 2^k)`,
//! and folds 512-byte blocks in place with `256^512`. Multiplications use uncarried `u64`
//! polynomial Karatsuba over a SIMD/auto-vectorized schoolbook basecase, with a single carry
//! pass per merge and zero heap allocation.

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod ifma;

use super::{bits, min_digits};
use crate::BufferTooSmall;

/// Digit base: `58^4 = 11_316_496`.
const BASE: u64 = 58u64.pow(4);

/// Minimum significant byte length where the stack encoder beats `encode_batched`.
/// Measured on Apple M5 Pro: break-even at 96 bytes (1.02x), 1.15x faster at 112 bytes
/// and 1.38x at 128 bytes.
#[cfg(all(feature = "alloc", not(feature = "cache")))]
pub(crate) const MIN_BYTES: usize = 112;

/// Maximum input bytes handled by the small (2.75 KiB of arrays on the stack) frame.
const SMALL_MAX_BYTES: usize = 512;

/// Maximum input bytes handled by the medium stack encoder.
pub(crate) const MAX_BYTES: usize = 4096;

/// Digit capacity for a 512-byte block (`256^512` has 175 base-58^4 digits).
const CHUNK_DIGITS: usize = 175;

/// Digit capacity for `MAX_BYTES` (`256^4096 - 1` has 1399 base-58^4 digits).
const MAX_DIGITS: usize = 1400;

/// Schoolbook cutoff for polynomial multiplication in base 58^4.
/// Both operands are at most this length in [`poly_schoolbook`].
/// Measured on Apple M5 Pro: 44 beats both 24 (by 8-12%) and 88 (by 13-17%) at 1-4 KiB.
const KARATSUBA_THRESHOLD: usize = 44;

/// Karatsuba scratch in u32s. Each split needs 2m sums and m u64 differences
/// (or at most m overlapping coefficients). The longest path is 175 -> 88 -> 44.
const MEDIUM_K_SCRATCH: usize = 176 + 88;
/// Maximum Karatsuba recursion scratch for operands up to 88 (`256 + 256` -> 88 -> 44).
const SMALL_K_SCRATCH: usize = 88;

/// `256^bytes` in base 58^4, least significant digit first.
const fn pow256_base4<const D: usize>(bytes: usize) -> [u32; D] {
    let mut digits = [0u32; D];
    digits[0] = 1;
    let mut len = 1;
    // Multiply by 2^32 per step (`2^32 * (58^4 - 1) < 2^56`, fits u64).
    let words = bytes / 4;
    let mut step = 0;
    while step < words {
        let mut carry = 0u64;
        let mut i = 0;
        while i < len {
            let v = ((digits[i] as u64) << 32) + carry;
            digits[i] = (v % BASE) as u32;
            carry = v / BASE;
            i += 1;
        }
        while carry != 0 {
            digits[len] = (carry % BASE) as u32;
            len += 1;
            carry /= BASE;
        }
        step += 1;
    }
    assert!(bytes.is_multiple_of(4) && len == D);
    digits
}

/// Squares a base-58^4 number at compile time.
const fn square_base4<const N: usize, const D: usize>(a: &[u32; N]) -> [u32; D] {
    assert!(2 * N <= 176);
    let mut sums = [0u64; 176];
    let mut i = 0;
    while i < N {
        let ai = a[i] as u64;
        let mut j = 0;
        while j < N {
            sums[i + j] += ai * a[j] as u64;
            j += 1;
        }
        i += 1;
    }
    let mut out = [0u32; D];
    let mut carry = 0u64;
    let mut i = 0;
    while i < 2 * N {
        let v = sums[i] + carry;
        let d = (v % BASE) as u32;
        carry = v / BASE;
        if i < D {
            out[i] = d;
        } else {
            assert!(d == 0);
        }
        i += 1;
    }
    assert!(carry == 0 && out[D - 1] != 0);
    out
}

const POW_64: [u32; 22] = pow256_base4::<22>(64);
const POW_128: [u32; 44] = square_base4::<22, 44>(&POW_64);
const POW_256: [u32; 88] = square_base4::<44, 88>(&POW_128);
const POW_512: [u32; CHUNK_DIGITS] = square_base4::<88, CHUNK_DIGITS>(&POW_256);

const BLOCK_POWERS: [(usize, &[u32]); 3] = [(64, &POW_64), (128, &POW_128), (256, &POW_256)];

// Verify polynomial Karatsuba overflow bounds at compile time:
// max recursion depth for operands <= 175 with threshold 44 is 2 (175 -> 88 -> 44).
// Sum coefficients stay below `4 * BASE < 2^26 < u32::MAX`, and leaf sums stay below
// `44 * (4 * BASE)^2 < 2^58 << u64::MAX`.
const _: () = {
    let max_coeff: u128 = 4 * (BASE as u128 - 1);
    assert!(max_coeff <= u32::MAX as u128);
    let max_leaf_sum: u128 = KARATSUBA_THRESHOLD as u128 * max_coeff * max_coeff;
    assert!(max_leaf_sum + max_leaf_sum <= u64::MAX as u128);
};

/// Encodes `x` (after stripping `zeros` leading zero bytes) into `output` using stack
/// storage only. Requires `x.len() <= MAX_BYTES`.
#[inline]
pub(crate) fn encode_parts(
    zeros: usize,
    x: &[u8],
    output: &mut [u8],
) -> Result<usize, BufferTooSmall> {
    if x.len() <= SMALL_MAX_BYTES {
        encode_small(zeros, x, output)
    } else {
        encode_medium(zeros, x, output)
    }
}

/// Encodes a staged `Base58Check` frame sitting in `output[zeros..end]` using stack
/// storage only. Requires `end - zeros <= MAX_BYTES`.
#[cfg(all(feature = "check", feature = "alloc", not(feature = "cache")))]
#[inline]
pub(crate) fn encode_staged(
    zeros: usize,
    end: usize,
    output: &mut [u8],
) -> Result<usize, BufferTooSmall> {
    if end - zeros <= SMALL_MAX_BYTES {
        encode_staged_small(zeros, end, output)
    } else {
        encode_staged_medium(zeros, end, output)
    }
}

fn preflight(zeros: usize, x: &[u8], capacity: usize) -> Result<(), BufferTooSmall> {
    assert!(
        x.len() <= MAX_BYTES,
        "{} bytes exceeds stack encoder limit",
        x.len()
    );
    let min = if x.is_empty() { 0 } else { min_digits(bits(x)) };
    if capacity.checked_sub(zeros).is_none_or(|rem| rem < min) {
        return Err(BufferTooSmall);
    }
    Ok(())
}

// Out-of-line so tiny encodes never allocate stack frames or trigger stack probes.
#[cfg_attr(not(target_family = "wasm"), inline(never))]
fn encode_small(zeros: usize, x: &[u8], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    preflight(zeros, x, output.len())?;
    let mut digits = [0u32; CHUNK_DIGITS + 1];
    let len = convert_small(x, &mut digits);
    write_base4(zeros, &digits[..len], output)
}

#[cfg(all(feature = "check", feature = "alloc", not(feature = "cache")))]
#[cfg_attr(not(target_family = "wasm"), inline(never))]
fn encode_staged_small(
    zeros: usize,
    end: usize,
    output: &mut [u8],
) -> Result<usize, BufferTooSmall> {
    let mut digits = [0u32; CHUNK_DIGITS + 1];
    let len = convert_small(&output[zeros..end], &mut digits);
    write_base4(zeros, &digits[..len], output)
}

#[inline(always)]
fn convert_small(x: &[u8], digits: &mut [u32; CHUNK_DIGITS + 1]) -> usize {
    let mut prod = [0u64; CHUNK_DIGITS + 1];
    let mut k_u64 = [0u64; SMALL_K_SCRATCH / 2];
    let mut k_u32 = [0u32; SMALL_K_SCRATCH];
    convert_block(x, digits, &mut prod, &mut k_u64, &mut k_u32)
}

// Separate larger frame (~12.3 KiB of arrays) for inputs above 512 bytes.
#[cfg_attr(not(target_family = "wasm"), inline(never))]
fn encode_medium(zeros: usize, x: &[u8], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    preflight(zeros, x, output.len())?;
    let mut acc = [0u32; MAX_DIGITS];
    let len = convert_medium(x, &mut acc);
    write_base4(zeros, &acc[..len], output)
}

#[cfg(all(feature = "check", feature = "alloc", not(feature = "cache")))]
#[cfg_attr(not(target_family = "wasm"), inline(never))]
fn encode_staged_medium(
    zeros: usize,
    end: usize,
    output: &mut [u8],
) -> Result<usize, BufferTooSmall> {
    let mut acc = [0u32; MAX_DIGITS];
    let len = convert_medium(&output[zeros..end], &mut acc);
    write_base4(zeros, &acc[..len], output)
}

#[inline(always)]
fn convert_medium(x: &[u8], acc: &mut [u32; MAX_DIGITS]) -> usize {
    let mut lo_buf = [0u32; CHUNK_DIGITS + 1];
    let mut prod = [0u64; 2 * CHUNK_DIGITS + 2];
    let mut hi_carry = [0u64; CHUNK_DIGITS];
    let mut k_u64 = [0u64; MEDIUM_K_SCRATCH / 2];
    let mut k_u32 = [0u32; MEDIUM_K_SCRATCH];

    let (head, chunks) = x.as_rchunks::<SMALL_MAX_BYTES>();
    let mut chunks_iter = chunks.iter();
    let mut acc_len = if !head.is_empty() {
        convert_block(head, acc, &mut prod, &mut k_u64, &mut k_u32)
    } else if let Some(first) = chunks_iter.next() {
        convert_block(first, acc, &mut prod, &mut k_u64, &mut k_u32)
    } else {
        0
    };
    for chunk in chunks_iter {
        let lo_len = convert_block(chunk, &mut lo_buf, &mut prod, &mut k_u64, &mut k_u32);
        acc_len = mul_add_pow512(
            acc,
            acc_len,
            &lo_buf[..lo_len],
            &mut prod,
            &mut hi_carry,
            &mut k_u64,
            &mut k_u32,
        );
    }
    acc_len
}

/// Converts a block of at most `512` bytes into trimmed base-58^4 digits in `out`.
fn convert_block(
    x: &[u8],
    out: &mut [u32],
    prod: &mut [u64],
    k_u64: &mut [u64],
    k_u32: &mut [u32],
) -> usize {
    if x.len() <= 64 {
        return leaf_base4_into(x, out);
    }
    // Pick the largest power-of-two multiple of 64 strictly below `x.len()`.
    let idx = if x.len() > 256 {
        2
    } else if x.len() > 128 {
        1
    } else {
        0
    };
    let (step, power) = BLOCK_POWERS[idx];
    let (hi, lo) = x.split_at(x.len() - step);
    let half = power.len();
    let (lo_buf, hi_buf) = out.split_at_mut(half);
    let hi_len = convert_block(hi, hi_buf, prod, k_u64, k_u32);
    let lo_len = convert_block(lo, lo_buf, prod, k_u64, k_u32);
    if hi_len == 0 {
        return lo_len;
    }
    let total = hi_len + power.len();
    poly_mul(
        &mut prod[..total],
        &out[half..half + hi_len],
        power,
        k_u64,
        k_u32,
    );
    let c = carry_chunk(&mut out[..total], &prod[..total], lo_len, 0);
    debug_assert_eq!(c, 0);
    trim(&out[..total])
}

/// Computes `acc = acc * 256^512 + lo` in place using rolling `CHUNK_DIGITS`-wide blocks.
fn mul_add_pow512(
    acc: &mut [u32],
    acc_len: usize,
    lo: &[u32],
    prod: &mut [u64],
    hi_carry: &mut [u64; CHUNK_DIGITS],
    k_u64: &mut [u64],
    k_u32: &mut [u32],
) -> usize {
    if acc_len == 0 {
        acc[..lo.len()].copy_from_slice(lo);
        return lo.len();
    }
    const P: usize = CHUNK_DIGITS;
    let power = &POW_512;
    let mut carry_len = 0usize;
    let mut scalar_carry = 0u64;
    let mut base = 0usize;
    while base < acc_len {
        let chunk_len = (acc_len - base).min(P);
        let prod_len = chunk_len + P;
        poly_mul(
            &mut prod[..prod_len],
            &acc[base..base + chunk_len],
            power,
            k_u64,
            k_u32,
        );
        for (dst, &hc) in prod[..carry_len].iter_mut().zip(&hi_carry[..carry_len]) {
            *dst += hc;
        }
        if base == 0 {
            for (dst, &d) in prod[..lo.len()].iter_mut().zip(lo) {
                *dst += u64::from(d);
            }
        }
        if base + P < acc_len {
            // Full interior block: emit low `P` digits, save top `P` coefficients.
            scalar_carry = carry_chunk(&mut acc[base..base + P], &prod[..P], 0, scalar_carry);
            hi_carry.copy_from_slice(&prod[P..2 * P]);
            carry_len = P;
        } else {
            // Final block: emit all `chunk_len + P` digits.
            let c = carry_chunk(
                &mut acc[base..base + prod_len],
                &prod[..prod_len],
                0,
                scalar_carry,
            );
            debug_assert_eq!(c, 0);
            return trim(&acc[..base + prod_len]);
        }
        base += chunk_len;
    }
    unreachable!("acc_len > 0 terminates on the final block")
}

/// Converts at most 64 big-endian bytes to trimmed base-58^4 digits in `out`.
fn leaf_base4_into(bytes: &[u8], out: &mut [u32]) -> usize {
    let mut buf;
    let block = if let Ok(block) = <&[u8; 64]>::try_from(bytes) {
        block
    } else {
        let (_, bytes) = super::split_zeros(bytes);
        if bytes.is_empty() {
            return 0;
        }
        if bytes.len() <= 8 {
            let mut v = bytes.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
            let mut len = 0;
            while v != 0 {
                out[len] = (v % BASE) as u32;
                len += 1;
                v /= BASE;
            }
            return len;
        }
        buf = [0u8; 64];
        buf[64 - bytes.len()..].copy_from_slice(bytes);
        &buf
    };
    // Empty interior leaves contribute no digits. The parent still shifts
    // its high part by the original block width, including these zeros.
    if *block == [0; 64] {
        return 0;
    }
    let cols = super::matrix::fixed::columns_64(block);
    let len = trim(&cols[..22]);
    out[..len].copy_from_slice(&cols[..len]);
    len
}

#[inline(always)]
fn trim(digits: &[u32]) -> usize {
    digits.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1)
}

/// Exact polynomial product `out[k] = sum_{i + j = k} a[i] * b[j]` (with `out[na + nb - 1] = 0`).
/// Uses uncarried Karatsuba down to [`KARATSUBA_THRESHOLD`].
fn poly_mul(
    out: &mut [u64],
    a: &[u32],
    b: &[u32],
    scratch_u64: &mut [u64],
    scratch_u32: &mut [u32],
) {
    debug_assert_eq!(out.len(), a.len() + b.len());
    let (a, b) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if a.is_empty() {
        out.fill(0);
        return;
    }
    if b.len() <= KARATSUBA_THRESHOLD {
        poly_schoolbook(out, a, b);
        return;
    }
    let m = b.len().div_ceil(2);
    if a.len() <= m {
        let (b0, b1) = b.split_at(m);
        let n0 = a.len() + b0.len();
        let n1 = a.len() + b1.len();
        poly_mul(&mut out[..n0], a, b0, scratch_u64, scratch_u32);
        // Only the overlapping a.len() coefficients need to survive.
        let (overlap, rest) = scratch_u64.split_at_mut(a.len());
        overlap.copy_from_slice(&out[m..n0]);
        poly_mul(&mut out[m..m + n1], a, b1, rest, scratch_u32);
        for (dst, &v) in out[m..n0].iter_mut().zip(overlap.iter()) {
            *dst += v;
        }
        return;
    }
    let (a0, a1) = a.split_at(m);
    let (b0, b1) = b.split_at(m);
    let n2 = a1.len() + b1.len();
    poly_mul(&mut out[..2 * m], a0, b0, scratch_u64, scratch_u32);
    poly_mul(&mut out[2 * m..], a1, b1, scratch_u64, scratch_u32);
    let (s_ab, rest_u32) = scratch_u32.split_at_mut(2 * m);
    let (sa, sb) = s_ab.split_at_mut(m);
    for i in 0..a1.len() {
        sa[i] = a0[i] + a1[i];
    }
    sa[a1.len()..].copy_from_slice(&a0[a1.len()..]);
    for i in 0..b1.len() {
        sb[i] = b0[i] + b1[i];
    }
    sb[b1.len()..].copy_from_slice(&b0[b1.len()..]);
    // Write z0=A+B*t, z2=C+D*t for t=X^m. Only B-C is
    // needed after the middle product, so retain it in m slots and write
    // (a0+a1)(b0+b1)=E+F*t directly over B,C. Reconstruct the four
    // product blocks as A, E-A+(B-C), F-D-(B-C), D. Here n2>=m
    // since b1 has >=m-1 terms and a1 is nonempty. D may be short.
    // The difference is taken modulo 2^64. Both final coefficients
    // are nonnegative and fit u64 by the exact-product bound.
    let (diff, rest_u64) = scratch_u64.split_at_mut(m);
    let (low, tail) = out.split_at_mut(m);
    let (mid, high) = tail.split_at_mut(2 * m);
    for i in 0..m {
        diff[i] = mid[i].wrapping_sub(mid[m + i]);
    }
    poly_mul(mid, sa, sb, rest_u64, rest_u32);
    let (left, right) = mid.split_at_mut(m);
    for i in 0..m {
        left[i] = left[i].wrapping_sub(low[i]).wrapping_add(diff[i]);
        right[i] = right[i].wrapping_sub(diff[i]);
    }
    for (d, &x) in right.iter_mut().zip(high.iter()) {
        *d -= x;
    }
    debug_assert_eq!(high.len(), n2 - m);
}

/// Schoolbook polynomial product for operands of length at most [`KARATSUBA_THRESHOLD`].
#[inline(always)]
fn poly_schoolbook(out: &mut [u64], a: &[u32], b: &[u32]) {
    debug_assert_eq!(out.len(), a.len() + b.len());
    debug_assert!(a.len() <= KARATSUBA_THRESHOLD && b.len() <= KARATSUBA_THRESHOLD);
    core::cfg_select! {
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ) => {
            poly_schoolbook_neon(out, a, b);
        }
        all(target_arch = "x86_64", target_feature = "sse2") => {
            if crate::cpu::ifma() {
                // SAFETY: IFMA detection includes AVX-512F. The maximum two
                // sum branches in poly_mul bound both inputs by 4*(BASE-1).
                unsafe {
                    if a.len().max(b.len()) <= 22 {
                        ifma::product::<4>(out, a, b);
                    } else {
                        ifma::product::<7>(out, a, b);
                    }
                }
            } else if crate::cpu::avx512f() {
                // SAFETY: `avx512f` detection succeeded.
                unsafe { poly_schoolbook_avx512(out, a, b) };
            } else if crate::cpu::avx2() {
                // SAFETY: `avx2` detection succeeded.
                unsafe { poly_schoolbook_avx2(out, a, b) };
            } else {
                poly_schoolbook_portable(out, a, b);
            }
        }
        _ => {
            poly_schoolbook_portable(out, a, b);
        }
    }
}

#[cfg(any(
    test,
    not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))
))]
fn poly_schoolbook_portable(out: &mut [u64], a: &[u32], b: &[u32]) {
    out.fill(0);
    for (i, &ai) in a.iter().enumerate() {
        let ai = u64::from(ai);
        for (acc, &bj) in out[i..i + b.len()].iter_mut().zip(b) {
            *acc += ai * u64::from(bj);
        }
    }
}

/// AVX-512F schoolbook convolution accumulating 8 consecutive `u64` output coefficients
/// per ZMM register (`vpmovzxdq` + `vpmuludq` + `vpaddq`), unrolled by 2 in `i`.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "avx512f")]
fn poly_schoolbook_avx512(out: &mut [u64], a: &[u32], b: &[u32]) {
    use core::arch::x86_64::*;

    let na = a.len();
    let nb = b.len();
    if na == 0 || nb == 0 {
        out.fill(0);
        return;
    }
    let mut b_pad = [0u32; KARATSUBA_THRESHOLD + 15];
    b_pad[7..7 + nb].copy_from_slice(b);
    let len = na + nb;
    let octs = len / 8;
    let bp = b_pad.as_ptr();
    let ap = a.as_ptr();
    let op = out.as_mut_ptr();
    let mut q = 0;
    while q < octs {
        let k = 8 * q;
        let i_lo = (k + 1).saturating_sub(nb);
        let i_hi = (k + 8).min(na);
        let mut acc0 = _mm512_setzero_si512();
        let mut acc1 = _mm512_setzero_si512();
        let mut i = i_lo;
        while i + 2 <= i_hi {
            // SAFETY: `i + 1 < i_hi <= na`, `6 + k - i >= 0`, and `7 + k - i + 8 <= nb + 15`.
            unsafe {
                let a0 = _mm512_set1_epi64(i64::from(*ap.add(i)));
                let a1 = _mm512_set1_epi64(i64::from(*ap.add(i + 1)));
                let b0 = _mm512_cvtepu32_epi64(_mm256_loadu_si256(bp.add(7 + k - i).cast()));
                let b1 = _mm512_cvtepu32_epi64(_mm256_loadu_si256(bp.add(6 + k - i).cast()));
                acc0 = _mm512_add_epi64(acc0, _mm512_mul_epu32(a0, b0));
                acc1 = _mm512_add_epi64(acc1, _mm512_mul_epu32(a1, b1));
            }
            i += 2;
        }
        if i < i_hi {
            // SAFETY: `i < i_hi <= na`, `7 + k - i >= 0`, and `7 + k - i + 8 <= nb + 15`.
            unsafe {
                let a0 = _mm512_set1_epi64(i64::from(*ap.add(i)));
                let b0 = _mm512_cvtepu32_epi64(_mm256_loadu_si256(bp.add(7 + k - i).cast()));
                acc0 = _mm512_add_epi64(acc0, _mm512_mul_epu32(a0, b0));
            }
        }
        // SAFETY: `k + 8 <= len == out.len()`.
        unsafe { _mm512_storeu_si512(op.add(k).cast(), _mm512_add_epi64(acc0, acc1)) };
        q += 1;
    }
    let mut k = 8 * octs;
    if k + 4 <= len {
        let i_lo = (k + 1).saturating_sub(nb);
        let i_hi = (k + 4).min(na);
        let mut acc = _mm256_setzero_si256();
        let mut i = i_lo;
        while i < i_hi {
            // SAFETY: `i < i_hi <= na`, `7 + k - i >= 4`, and `7 + k - i + 4 <= nb + 14`.
            unsafe {
                let a0 = _mm256_set1_epi64x(i64::from(*ap.add(i)));
                let b0 = _mm256_cvtepu32_epi64(_mm_loadu_si128(bp.add(7 + k - i).cast()));
                acc = _mm256_add_epi64(acc, _mm256_mul_epu32(a0, b0));
            }
            i += 1;
        }
        // SAFETY: `k + 4 <= len == out.len()`.
        unsafe { _mm256_storeu_si256(op.add(k).cast(), acc) };
        k += 4;
    }
    while k < len {
        let i_lo = (k + 1).saturating_sub(nb);
        let i_hi = (k + 1).min(na);
        let mut s = 0u64;
        let mut i = i_lo;
        while i < i_hi {
            s += u64::from(a[i]) * u64::from(b[k - i]);
            i += 1;
        }
        out[k] = s;
        k += 1;
    }
}

/// AVX2 schoolbook convolution accumulating 8 consecutive `u64` output coefficients per
/// pair of YMM registers (`vpmovzxdq` + `vpmuludq` + `vpaddq`).
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "avx2")]
fn poly_schoolbook_avx2(out: &mut [u64], a: &[u32], b: &[u32]) {
    use core::arch::x86_64::*;

    let na = a.len();
    let nb = b.len();
    if na == 0 || nb == 0 {
        out.fill(0);
        return;
    }
    let mut b_pad = [0u32; KARATSUBA_THRESHOLD + 15];
    b_pad[7..7 + nb].copy_from_slice(b);
    let len = na + nb;
    let octs = len / 8;
    let bp = b_pad.as_ptr();
    let ap = a.as_ptr();
    let op = out.as_mut_ptr();
    let mut q = 0;
    while q < octs {
        let k = 8 * q;
        let i_lo = (k + 1).saturating_sub(nb);
        let i_hi = (k + 8).min(na);
        let mut lo = _mm256_setzero_si256();
        let mut hi = _mm256_setzero_si256();
        let mut i = i_lo;
        while i < i_hi {
            // SAFETY: `i < i_hi <= na`, `7 + k - i >= 0`, and `11 + k - i + 4 <= nb + 15`.
            unsafe {
                let av = _mm256_set1_epi64x(i64::from(*ap.add(i)));
                let b0 = _mm256_cvtepu32_epi64(_mm_loadu_si128(bp.add(7 + k - i).cast()));
                let b1 = _mm256_cvtepu32_epi64(_mm_loadu_si128(bp.add(11 + k - i).cast()));
                lo = _mm256_add_epi64(lo, _mm256_mul_epu32(av, b0));
                hi = _mm256_add_epi64(hi, _mm256_mul_epu32(av, b1));
            }
            i += 1;
        }
        // SAFETY: `k + 8 <= len == out.len()`.
        unsafe {
            _mm256_storeu_si256(op.add(k).cast(), lo);
            _mm256_storeu_si256(op.add(k + 4).cast(), hi);
        }
        q += 1;
    }
    let mut k = 8 * octs;
    if k + 4 <= len {
        let i_lo = (k + 1).saturating_sub(nb);
        let i_hi = (k + 4).min(na);
        let mut acc = _mm256_setzero_si256();
        let mut i = i_lo;
        while i < i_hi {
            // SAFETY: `i < i_hi <= na`, `7 + k - i >= 4`, and `7 + k - i + 4 <= nb + 14`.
            unsafe {
                let av = _mm256_set1_epi64x(i64::from(*ap.add(i)));
                let b0 = _mm256_cvtepu32_epi64(_mm_loadu_si128(bp.add(7 + k - i).cast()));
                acc = _mm256_add_epi64(acc, _mm256_mul_epu32(av, b0));
            }
            i += 1;
        }
        // SAFETY: `k + 4 <= len == out.len()`.
        unsafe { _mm256_storeu_si256(op.add(k).cast(), acc) };
        k += 4;
    }
    while k < len {
        let i_lo = (k + 1).saturating_sub(nb);
        let i_hi = (k + 1).min(na);
        let mut s = 0u64;
        let mut i = i_lo;
        while i < i_hi {
            s += u64::from(a[i]) * u64::from(b[k - i]);
            i += 1;
        }
        out[k] = s;
        k += 1;
    }
}

/// NEON schoolbook convolution accumulating 8 consecutive `u64` output coefficients in
/// four vector registers across all `a[i]`, unrolled by 4 in `i` with `vmlal_laneq_u32`
/// (zero GPR-to-NEON moves, 32 multiply-adds per 4 vector loads).
#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
fn poly_schoolbook_neon(out: &mut [u64], a: &[u32], b: &[u32]) {
    use core::arch::aarch64::*;

    let na = a.len();
    let nb = b.len();
    if na == 0 || nb == 0 {
        out.fill(0);
        return;
    }
    let mut b_pad = [core::mem::MaybeUninit::<u32>::uninit(); KARATSUBA_THRESHOLD + 15];
    // SAFETY: `nb <= KARATSUBA_THRESHOLD`, so `0..7`, `7..7 + nb`, and `7 + nb..15 + nb`
    // are disjoint and within `b_pad`; afterwards `b_pad[..nb + 15]` is fully initialized.
    unsafe {
        let bp = b_pad.as_mut_ptr().cast::<u32>();
        bp.write_bytes(0, 7);
        core::ptr::copy_nonoverlapping(b.as_ptr(), bp.add(7), nb);
        bp.add(7 + nb).write_bytes(0, 8);
    }
    let len = na + nb;
    let octs = len / 8;
    // SAFETY: NEON is enabled at compile time. `b_pad[..nb + 15]` is initialized.
    // For each `k = 8 * q` and `i` in `i_lo..i_hi` (`i_lo = (k + 1).saturating_sub(nb)`,
    // `i_hi = (k + 8).min(na)`):
    // - In the 4-way loop (`i + 4 <= i_hi <= k + 8`), `base = 4 + k - i >= 0` and
    //   `base + 12 <= nb + 15`.
    // - In the tail (`i < i_hi <= k + 8`), `7 + k - i >= 0` and `11 + k - i + 4 <= nb + 14`.
    // `k + 8 <= out.len()`.
    unsafe {
        let bp = b_pad.as_ptr().cast::<u32>();
        let ap = a.as_ptr();
        for q in 0..octs {
            let k = 8 * q;
            let i_lo = (k + 1).saturating_sub(nb);
            let i_hi = (k + 8).min(na);
            let (mut lo0, mut hi0) = (vdupq_n_u64(0), vdupq_n_u64(0));
            let (mut lo1, mut hi1) = (vdupq_n_u64(0), vdupq_n_u64(0));
            let mut i = i_lo;
            while i + 4 <= i_hi {
                let av = vld1q_u32(ap.add(i));
                let base = bp.add(4 + k - i);
                let w0 = vld1q_u32(base);
                let w1 = vld1q_u32(base.add(4));
                let w2 = vld1q_u32(base.add(8));

                let a3 = w0;
                let b3 = w1;
                let a2 = vextq_u32::<1>(w0, w1);
                let b2 = vextq_u32::<1>(w1, w2);
                let a1 = vextq_u32::<2>(w0, w1);
                let b1 = vextq_u32::<2>(w1, w2);
                let a0 = vextq_u32::<3>(w0, w1);
                let b0 = vextq_u32::<3>(w1, w2);

                lo0 = vmlal_laneq_u32::<0>(lo0, vget_low_u32(a0), av);
                hi0 = vmlal_high_laneq_u32::<0>(hi0, a0, av);
                lo1 = vmlal_laneq_u32::<0>(lo1, vget_low_u32(b0), av);
                hi1 = vmlal_high_laneq_u32::<0>(hi1, b0, av);

                lo0 = vmlal_laneq_u32::<1>(lo0, vget_low_u32(a1), av);
                hi0 = vmlal_high_laneq_u32::<1>(hi0, a1, av);
                lo1 = vmlal_laneq_u32::<1>(lo1, vget_low_u32(b1), av);
                hi1 = vmlal_high_laneq_u32::<1>(hi1, b1, av);

                lo0 = vmlal_laneq_u32::<2>(lo0, vget_low_u32(a2), av);
                hi0 = vmlal_high_laneq_u32::<2>(hi0, a2, av);
                lo1 = vmlal_laneq_u32::<2>(lo1, vget_low_u32(b2), av);
                hi1 = vmlal_high_laneq_u32::<2>(hi1, b2, av);

                lo0 = vmlal_laneq_u32::<3>(lo0, vget_low_u32(a3), av);
                hi0 = vmlal_high_laneq_u32::<3>(hi0, a3, av);
                lo1 = vmlal_laneq_u32::<3>(lo1, vget_low_u32(b3), av);
                hi1 = vmlal_high_laneq_u32::<3>(hi1, b3, av);
                i += 4;
            }
            while i < i_hi {
                let b0 = vld1q_u32(bp.add(7 + k - i));
                let b1 = vld1q_u32(bp.add(11 + k - i));
                let ai = *ap.add(i);
                lo0 = vmlal_n_u32(lo0, vget_low_u32(b0), ai);
                hi0 = vmlal_high_n_u32(hi0, b0, ai);
                lo1 = vmlal_n_u32(lo1, vget_low_u32(b1), ai);
                hi1 = vmlal_high_n_u32(hi1, b1, ai);
                i += 1;
            }
            vst1q_u64(out.as_mut_ptr().add(k), lo0);
            vst1q_u64(out.as_mut_ptr().add(k + 2), hi0);
            vst1q_u64(out.as_mut_ptr().add(k + 4), lo1);
            vst1q_u64(out.as_mut_ptr().add(k + 6), hi1);
        }
    }
    let mut k = 8 * octs;
    if k + 4 <= len {
        // SAFETY: `b_pad[..nb + 15]` is initialized; `7 + k - i >= 4` and `<= nb + 10`.
        unsafe {
            let bp = b_pad.as_ptr().cast::<u32>();
            let ap = a.as_ptr();
            let i_lo = (k + 1).saturating_sub(nb);
            let i_hi = (k + 4).min(na);
            let (mut lo, mut hi) = (vdupq_n_u64(0), vdupq_n_u64(0));
            for i in i_lo..i_hi {
                let bv = vld1q_u32(bp.add(7 + k - i));
                let ai = *ap.add(i);
                lo = vmlal_n_u32(lo, vget_low_u32(bv), ai);
                hi = vmlal_high_n_u32(hi, bv, ai);
            }
            vst1q_u64(out.as_mut_ptr().add(k), lo);
            vst1q_u64(out.as_mut_ptr().add(k + 2), hi);
        }
        k += 4;
    }
    while k < len {
        let i_lo = (k + 1).saturating_sub(nb);
        let i_hi = (k + 1).min(na);
        let mut s = 0u64;
        for i in i_lo..i_hi {
            s += u64::from(a[i]) * u64::from(b[k - i]);
        }
        out[k] = s;
        k += 1;
    }
}

/// Carries `coef[..len] + out[..add_len] + carry_in` into `out[..len]` in base `BASE` (58^4),
/// returning the carry out of the top digit. Each coefficient contains at most
/// `CHUNK_DIGITS` products and one low digit, even across a rolling block boundary.
/// The portable path runs four interleaved chains over quarters.
fn carry_chunk(out: &mut [u32], coef: &[u64], add_len: usize, carry_in: u64) -> u64 {
    debug_assert_eq!(out.len(), coef.len());
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if out.len() >= 32 && crate::cpu::ifma() {
        // SAFETY: IFMA detection includes AVX-512F.
        return unsafe { ifma::carry(out, coef, add_len, carry_in) };
    }
    const K: usize = 4;
    let len = out.len();
    if len < 16 {
        let mut c = carry_in;
        for i in 0..len {
            let add = if i < add_len { u64::from(out[i]) } else { 0 };
            let v = coef[i] + c + add;
            out[i] = (v % BASE) as u32;
            c = v / BASE;
        }
        return c;
    }
    let step = |digit: &mut u32, i: usize, carry: u64| {
        let add = if i < add_len { u64::from(*digit) } else { 0 };
        let value = coef[i] + carry + add;
        *digit = (value % BASE) as u32;
        value / BASE
    };
    let s = len / K;
    let mut carries = [carry_in, 0, 0, 0];
    let (quarters, _) = out.as_chunks_mut::<K>();
    let quarters = quarters.as_flattened_mut();
    let (ab, cd) = quarters.split_at_mut(quarters.len() / 2);
    let (a, b) = ab.split_at_mut(ab.len() / 2);
    let (c, d) = cd.split_at_mut(cd.len() / 2);
    for (j, (((a, b), c), d)) in a.iter_mut().zip(b).zip(c).zip(d).enumerate() {
        carries[0] = step(a, j, carries[0]);
        carries[1] = step(b, s + j, carries[1]);
        carries[2] = step(c, 2 * s + j, carries[2]);
        carries[3] = step(d, 3 * s + j, carries[3]);
    }
    for (i, digit) in (K * s..).zip(&mut out[K * s..]) {
        carries[K - 1] = step(digit, i, carries[K - 1]);
    }
    let mut carry_out = carries[K - 1];
    for (k, &ck) in carries[..K - 1].iter().enumerate() {
        let mut carry = ck;
        for digit in &mut out[(k + 1) * s..] {
            if carry == 0 {
                break;
            }
            let value = u64::from(*digit) + carry;
            *digit = (value % BASE) as u32;
            carry = value / BASE;
        }
        carry_out += carry;
    }
    carry_out
}

/// Writes `zeros` `'1'` bytes and the base-58^4 `digits` (least significant first, trimmed)
/// into `output`, returning the written length.
fn write_base4(zeros: usize, digits: &[u32], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    let Some((&top, rest)) = digits.split_last() else {
        let out = output.get_mut(..zeros).ok_or(BufferTooSmall)?;
        if zeros != 0 {
            out.fill(b'1');
        }
        return Ok(zeros);
    };
    let top = super::matrix::four_digits(u64::from(top));
    let skip = top.iter().take_while(|&&c| c == b'1').count();
    let n = zeros + 4 - skip + 4 * rest.len();
    let out = output.get_mut(..n).ok_or(BufferTooSmall)?;
    let (head, body) = out.split_at_mut(zeros + 4 - skip);
    if zeros != 0 {
        head[..zeros].fill(b'1');
    }
    head[zeros..].copy_from_slice(&top[skip..]);
    let chunks = body.as_chunks_mut::<4>().0;
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if rest.len() >= 16 && crate::cpu::ifma() && crate::cpu::vbmi() {
        // SAFETY: the two feature checks cover all of digits' target features.
        unsafe { ifma::digits(rest, chunks) };
        return Ok(n);
    }
    core::cfg_select! {
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ) => {
            super::matrix::digits_u32(rest, chunks);
        }
        _ => {
            for (o, &c) in chunks.iter_mut().zip(rest.iter().rev()) {
                *o = super::matrix::four_digits(u64::from(c));
            }
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::batched::encode_batched;
    use malachite_base::num::arithmetic::traits::PowerOf2;
    use malachite_base::num::conversion::traits::Digits;
    use malachite_nz::natural::Natural;
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    #[test]
    fn powers_match_malachite() {
        let base = Natural::from(BASE);
        for (bytes, digits) in [
            (64, POW_64.as_slice()),
            (128, POW_128.as_slice()),
            (256, POW_256.as_slice()),
            (512, POW_512.as_slice()),
        ] {
            let got = Natural::from_digits_asc(&base, digits.iter().map(|&d| Natural::from(d)));
            assert_eq!(
                got,
                Some(Natural::power_of_2(8 * bytes as u64)),
                "{bytes} B"
            );
        }
    }

    #[test]
    fn poly_schoolbook_and_karatsuba_match_portable() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x57AC_0001);
        for na in 0..=KARATSUBA_THRESHOLD {
            for nb in [0, 1, 2, 3, 4, 5, 15, 22, 31, 43, KARATSUBA_THRESHOLD] {
                let a: Vec<u32> = (0..na).map(|_| rng.next_u32() % BASE as u32).collect();
                let b: Vec<u32> = (0..nb).map(|_| rng.next_u32() % BASE as u32).collect();
                let mut want = vec![0u64; na + nb];
                let mut got = vec![0xA5A5_A5A5_A5A5_A5A5u64; na + nb];
                poly_schoolbook_portable(&mut want, &a, &b);
                poly_schoolbook(&mut got, &a, &b);
                assert_eq!(got, want, "{na} x {nb}");
            }
        }
        let mut k_u64 = [0u64; MEDIUM_K_SCRATCH / 2];
        let mut k_u32 = [0u32; MEDIUM_K_SCRATCH];
        for na in [0, 1, 22, 44, 45, 87, 88, 89, 130, 174, 175] {
            for nb in [0, 1, 22, 44, 45, 88, 120, 175] {
                for max in [false, true] {
                    let a: Vec<u32> = (0..na)
                        .map(|_| {
                            if max {
                                BASE as u32 - 1
                            } else {
                                rng.next_u32() % BASE as u32
                            }
                        })
                        .collect();
                    let b: Vec<u32> = (0..nb)
                        .map(|_| {
                            if max {
                                BASE as u32 - 1
                            } else {
                                rng.next_u32() % BASE as u32
                            }
                        })
                        .collect();
                    let mut want = vec![0u64; na + nb];
                    poly_schoolbook_portable(&mut want, &a, &b);
                    let mut got = vec![0xA5A5_A5A5_A5A5_A5A5u64; na + nb];
                    poly_mul(&mut got, &a, &b, &mut k_u64, &mut k_u32);
                    assert_eq!(got, want, "karatsuba {na} x {nb}, max={max}");
                }
            }
        }
    }

    #[test]
    fn carry_chunk_matches_serial() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x57AC_0002);
        for len in [0, 1, 3, 4, 15, 16, 17, 19, 20, 44, 88, 175, 176, 350] {
            for carry_in in [0, 1, BASE - 1, BASE * 17 + 5] {
                let coef: Vec<u64> = (0..len)
                    .map(|_| rng.next_u64() % (175 * (BASE - 1) * (BASE - 1)))
                    .collect();
                let init: Vec<u32> = (0..len).map(|_| rng.next_u32() % BASE as u32).collect();
                for add_len in [0, len / 2, len] {
                    let mut expected = init.clone();
                    let mut c = carry_in;
                    for i in 0..len {
                        let add = if i < add_len {
                            u64::from(expected[i])
                        } else {
                            0
                        };
                        let v = coef[i] + c + add;
                        expected[i] = (v % BASE) as u32;
                        c = v / BASE;
                    }
                    let mut got = init.clone();
                    let gc = carry_chunk(&mut got, &coef, add_len, carry_in);
                    assert_eq!((gc, got), (c, expected), "len={len}, add={add_len}");
                }
            }
        }
    }

    #[test]
    fn encode_stack_matches_batched_across_all_boundaries() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x57AC_0003);
        let check_one = |data: &[u8]| {
            let (zeros, x) = super::super::split_zeros(data);
            let mut want = vec![0; super::super::max_encoded_len(data.len())];
            let wn = encode_batched(data, &mut want).unwrap();
            want.truncate(wn);

            let mut out = vec![0xA5; wn + 16];
            let gn = encode_parts(zeros, x, &mut out[4..]).unwrap();
            assert_eq!(gn, wn, "len {}", data.len());
            assert_eq!(&out[4..4 + gn], &want[..], "len {}", data.len());
            assert!(out[..4].iter().all(|&b| b == 0xA5));
            assert!(out[4 + gn..].iter().all(|&b| b == 0xA5));

            // Exact buffer.
            let mut exact = vec![0xA5; wn];
            assert_eq!(encode_parts(zeros, x, &mut exact), Ok(wn));
            assert_eq!(exact, want);

            // One byte short.
            if wn > 0 {
                let mut short = vec![0xA5; wn - 1];
                assert_eq!(encode_parts(zeros, x, &mut short), Err(BufferTooSmall));
            }
        };

        // Every small size through 140, plus all power-of-two and chunk boundaries up to MAX_BYTES.
        let sizes = (0..=140).chain([
            191, 192, 193, 255, 256, 257, 383, 384, 385, 511, 512, 513, 575, 576, 577, 767, 768,
            769, 1023, 1024, 1025, 1535, 1536, 1537, 2047, 2048, 2049, 2559, 2560, 2561, 3071,
            3072, 3073, 3583, 3584, 3585, 4095, MAX_BYTES,
        ]);
        for len in sizes {
            let mut random = vec![0u8; len];
            rng.fill_bytes(&mut random);
            check_one(&random);
            check_one(&vec![0xFF; len]);
            check_one(&vec![0x00; len]);
            if len > 0 {
                let mut sparse = vec![0u8; len];
                sparse[0] = 1;
                sparse[len - 1] = 1;
                check_one(&sparse);
                let mut high = vec![0u8; len];
                high[0] = 0x80;
                check_one(&high);
                let mut inner_zero = vec![0xFF; len];
                inner_zero[len / 4..len / 2].fill(0);
                check_one(&inner_zero);
            }
        }
        // Leading zero prefix combined with max-size payload.
        let mut prefixed = vec![0u8; 17];
        prefixed.extend(core::iter::repeat_n(0xFFu8, MAX_BYTES));
        check_one(&prefixed);
    }

    #[cfg(all(feature = "check", feature = "alloc", not(feature = "cache")))]
    #[test]
    fn encode_staged_matches_batched() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x57AC_0004);
        for len in [
            112, 128, 255, 256, 511, 512, 513, 768, 1024, 2048, 3072, 4096,
        ] {
            for zeros in [0, 1, 7] {
                let mut frame = vec![0u8; zeros + len];
                rng.fill_bytes(&mut frame[zeros..]);
                frame[zeros] |= 1;
                let mut want = vec![0u8; super::super::max_encoded_len(frame.len())];
                let wn = encode_batched(&frame, &mut want).unwrap();
                want.truncate(wn);

                let mut out = vec![0xA5; wn + 8];
                out[..frame.len()].copy_from_slice(&frame);
                let gn = encode_staged(zeros, frame.len(), &mut out).unwrap();
                assert_eq!(gn, wn, "len={len}, zeros={zeros}");
                assert_eq!(&out[..gn], &want[..], "len={len}, zeros={zeros}");
                assert!(out[gn..].iter().all(|&b| b == 0xA5));
            }
        }
    }

    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    #[test]
    fn poly_schoolbook_x86_matches_portable() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x57AC_0005);
        for na in [0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 22, 31, 43, 44] {
            for nb in [0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 22, 31, 43, 44] {
                let a: Vec<u32> = (0..na)
                    .map(|_| rng.next_u32() % (4 * BASE as u32))
                    .collect();
                let b: Vec<u32> = (0..nb)
                    .map(|_| rng.next_u32() % (4 * BASE as u32))
                    .collect();
                let mut want = vec![0u64; na + nb];
                poly_schoolbook_portable(&mut want, &a, &b);
                if crate::cpu::avx2() {
                    let mut got = vec![0xA5A5_A5A5_A5A5_A5A5u64; na + nb];
                    // SAFETY: `avx2` detection succeeded.
                    unsafe { poly_schoolbook_avx2(&mut got, &a, &b) };
                    assert_eq!(got, want, "avx2 {na}x{nb}");
                }
                if crate::cpu::avx512f() {
                    let mut got = vec![0xA5A5_A5A5_A5A5_A5A5u64; na + nb];
                    // SAFETY: `avx512f` detection succeeded.
                    unsafe { poly_schoolbook_avx512(&mut got, &a, &b) };
                    assert_eq!(got, want, "avx512 {na}x{nb}");
                }
            }
        }
    }
}
