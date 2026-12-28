//! Stack-only divide-and-conquer encoding in base 58^4 for medium inputs.
//!
//! Splits the input into fixed 64-byte leaves converted by [`super::matrix::fixed::columns_64`],
//! merges up to 512-byte blocks with a binary tree using compile-time powers `256^(64 * 2^k)`,
//! and folds 512-byte blocks in place with `256^512`. Multiplications use uncarried `u64`
//! polynomial Karatsuba over a SIMD/auto-vectorized schoolbook basecase, with a single carry
//! pass per merge and zero heap allocation.

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod avx2;
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod ifma;
#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
mod neon;
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod sse2;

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

// Before the last fold at most MAX_BYTES - SMALL_MAX_BYTES bytes have
// been consumed. Their digits leave space for one incoming block.
const LOW_START: usize = MAX_DIGITS - (CHUNK_DIGITS + 1);
const _: () = assert!(super::max_encoded_len(MAX_BYTES - SMALL_MAX_BYTES).div_ceil(4) <= LOW_START);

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

// Separate larger frame (~11.7 KiB of arrays) for inputs above 512 bytes.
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

#[cfg_attr(any(target_arch = "x86_64", target_arch = "wasm32"), inline(never))]
#[cfg_attr(
    not(any(target_arch = "x86_64", target_arch = "wasm32")),
    inline(always)
)]
fn convert_medium(x: &[u8], acc: &mut [u32; MAX_DIGITS]) -> usize {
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
        debug_assert!(acc_len <= LOW_START);
        let lo_len = convert_block(
            chunk,
            &mut acc[LOW_START..],
            &mut prod,
            &mut k_u64,
            &mut k_u32,
        );
        acc_len = mul_add_pow512(
            acc,
            acc_len,
            lo_len,
            &mut prod,
            &mut hi_carry,
            &mut k_u64,
            &mut k_u32,
        );
    }
    acc_len
}

/// Convert a radix-tree leaf or its seed to little-endian base-58^5 words.
/// Keep the accumulator out of the recursive tree's stack frames.
#[cfg(all(
    not(feature = "cache"),
    any(
        all(target_arch = "x86_64", target_feature = "sse2"),
        target_arch = "wasm32"
    )
))]
#[inline(never)]
pub(crate) fn radix_leaf(x: &[u8], out: &mut [u32]) -> usize {
    debug_assert!(!x.is_empty() && x.len() <= MAX_BYTES);
    let mut acc = [0; MAX_DIGITS];
    let len = convert_medium(x, &mut acc);
    repack(&acc[..len], out)
}

/// Five base-58^4 words hold the same 20 digits as four base-58^5 words.
/// Each output word straddles at most two inputs. A nonzero fifth word
/// guarantees a nonzero fourth output, so only the padded tail needs trimming.
#[cfg(all(
    not(feature = "cache"),
    any(
        all(target_arch = "x86_64", target_feature = "sse2"),
        target_arch = "wasm32"
    )
))]
fn repack(digits: &[u32], out: &mut [u32]) -> usize {
    let pack5 = |[a, b, c, d, e]: [u32; 5]| -> [u32; 4] {
        [
            a + (b % 58) * (BASE as u32),
            b / 58 + (c % 58u32.pow(2)) * 58u32.pow(3),
            c / 58u32.pow(2) + (d % 58u32.pow(3)) * 58u32.pow(2),
            d / 58u32.pow(3) + e * 58,
        ]
    };
    let (whole, tail) = digits.as_chunks::<5>();
    let mut offset = 0;
    for &d in whole {
        out[offset..offset + 4].copy_from_slice(&pack5(d));
        offset += 4;
    }
    if !tail.is_empty() {
        let mut d = [0; 5];
        d[..tail.len()].copy_from_slice(tail);
        let last = pack5(d);
        let n = last.iter().rposition(|&v| v != 0).map_or(0, |j| j + 1);
        out[offset..offset + n].copy_from_slice(&last[..n]);
        offset += n;
    }
    offset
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
/// The low block occupies `lo_len` digits starting at `LOW_START`, past the live prefix.
fn mul_add_pow512(
    acc: &mut [u32; MAX_DIGITS],
    acc_len: usize,
    lo_len: usize,
    prod: &mut [u64],
    hi_carry: &mut [u64; CHUNK_DIGITS],
    k_u64: &mut [u64],
    k_u32: &mut [u32],
) -> usize {
    if acc_len == 0 {
        acc.copy_within(LOW_START..LOW_START + lo_len, 0);
        return lo_len;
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
            // Consume the low digits before any part of acc is overwritten.
            let lo = &acc[LOW_START..LOW_START + lo_len];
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
    // Scalar Wasm calls memcmp here. Partial leaves already passed the
    // nonzero check above, and a nonzero first byte rules out an empty leaf.
    let check_zero = !cfg!(all(target_family = "wasm", not(target_feature = "simd128")))
        || (bytes.len() == 64 && block[0] == 0);
    if check_zero && *block == [0; 64] {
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
            poly_schoolbook_128(out, a, b);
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
                unsafe { avx2::product(out, a, b) };
            } else {
                poly_schoolbook_128(out, a, b);
            }
        }
        _ => {
            // On Wasm SIMD128, rolling products and tiled widening multiplies
            // did not consistently beat this loop in the V8 encoder.
            poly_schoolbook_portable(out, a, b);
        }
    }
}

fn poly_schoolbook_portable(out: &mut [u64], a: &[u32], b: &[u32]) {
    out.fill(0);
    for (i, &ai) in a.iter().enumerate() {
        let ai = u64::from(ai);
        for (acc, &bj) in out[i..i + b.len()].iter_mut().zip(b) {
            *acc += ai * u64::from(bj);
        }
    }
}

/// Same window schedule as IFMA, with separate widening products and additions.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "avx512f")]
fn poly_schoolbook_avx512(out: &mut [u64], a: &[u32], b: &[u32]) {
    if a.len().max(b.len()) <= 22 {
        ifma::product_f::<4>(out, a, b);
    } else {
        ifma::product_f::<7>(out, a, b);
    }
}

/// SSE2 and NEON keep 24 coefficients live, advancing two rows at a time.
/// Two 22-column stripes cover the largest product. The second stripe
/// adds to the first over exactly `a.len()` coefficients.
#[cfg(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )
))]
fn poly_schoolbook_128(out: &mut [u64], a: &[u32], b: &[u32]) {
    #[cfg(target_arch = "aarch64")]
    use neon::stripe;
    #[cfg(target_arch = "x86_64")]
    use sse2::stripe;

    const { assert!(KARATSUBA_THRESHOLD == 44) }
    if a.len().min(b.len()) < 4 {
        // Short rows do not amortize the padded input.
        poly_schoolbook_portable(out, a, b);
    } else if b.len() <= 22 {
        stripe::<false>(out, a, b);
    } else {
        stripe::<false>(&mut out[..22 + a.len()], a, &b[..22]);
        // For odd row counts the last pair reads one coefficient
        // beyond the overlap. It has no addend.
        out[22 + a.len()] = 0;
        stripe::<true>(&mut out[22..], a, &b[22..]);
    }
}

#[cfg(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )
))]
/// Repair a remaining overflow including any chain of BASE-1 digits.
#[cold]
fn normalize_extra(out: &mut [u32]) -> u64 {
    let mut carry = 0;
    for d in out {
        let x = *d + carry;
        carry = u32::from(x >= BASE as u32);
        *d = x - carry * BASE as u32;
    }
    u64::from(carry)
}

/// Short inputs and the final incomplete vector of each SIMD kernel.
#[inline(always)]
fn carry_serial(out: &mut [u32], coef: &[u64], add_len: usize, mut carry: u64) -> u64 {
    debug_assert_eq!(out.len(), coef.len());
    for (i, (dst, &c)) in out.iter_mut().zip(coef).enumerate() {
        let v = c + carry + if i < add_len { u64::from(*dst) } else { 0 };
        *dst = (v % BASE) as u32;
        carry = v / BASE;
    }
    carry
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
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if out.len() >= 32 && crate::cpu::avx2() {
        // SAFETY: AVX2 detection succeeded.
        return unsafe { avx2::carry(out, coef, add_len, carry_in) };
    }
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    if out.len() >= 32 {
        return neon::carry(out, coef, add_len, carry_in);
    }
    // The two-lane SSE2 carry lost to the four independent chains
    // below on long blocks with addends. On Wasm SIMD128, LLVM 23
    // lowered widening products by constant reciprocals to i64x2.mul,
    // making the vector carry slower on V8.
    const K: usize = 4;
    let len = out.len();
    if len < 16 {
        return carry_serial(out, coef, add_len, carry_in);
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
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if rest.len() >= 8 && crate::cpu::avx2() {
        // SAFETY: the CPU has AVX2.
        unsafe { super::matrix::digits_u32(rest, chunks) };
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
            // SSE2 formatting and overlapping SIMD128 stores on V8
            // did not consistently improve whole-encoder timings.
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
            for nb in 0..=KARATSUBA_THRESHOLD {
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
    fn carry_kernels_match_serial_at_boundaries() {
        check_carry(carry_chunk);
        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        if crate::cpu::avx2() {
            // SAFETY: AVX2 was detected. Exercise this path even on IFMA hosts.
            check_carry(|out, coef, add, initial| unsafe { avx2::carry(out, coef, add, initial) });
        }
    }

    fn check_carry(carry: impl Fn(&mut [u32], &[u64], usize, u64) -> u64) {
        const MAX_COEF: u64 = CHUNK_DIGITS as u64 * (BASE - 1).pow(2) + BASE - 1;
        const MAX_CARRY: u64 = CHUNK_DIGITS as u64 * BASE;
        let c = (MAX_COEF / BASE - 1) * BASE;

        // This multiple of BASE makes the first AVX2 estimate two short.
        assert_eq!(c / BASE - (((c >> 23) * ((1u64 << 55) / BASE)) >> 32), 2);
        for len in [3, 4, 5, 31, 32, 33, 34, 35, 44, 88, 175, 350] {
            let mut coef = vec![MAX_COEF; len];
            for (i, x) in coef.iter_mut().enumerate() {
                *x = [MAX_COEF, c - 1, c, c + 1, BASE, BASE - 1, 0][i % 7];
            }
            for add in (0..=len.min(8)).chain([len / 2, len]) {
                let mut buf = vec![BASE as u32 - 1; len + 2];
                let out = &mut buf[1..=len];
                let last = carry(out, &coef, add, MAX_CARRY);
                let mut expected = MAX_CARRY;
                for (i, (&v, &digit)) in coef.iter().zip(&*out).enumerate() {
                    let x = v + expected + if i < add { BASE - 1 } else { 0 };
                    assert_eq!(u64::from(digit), x % BASE, "{len}, {add}, {i}");
                    expected = x / BASE;
                }
                assert_eq!(last, expected);
                assert_eq!([buf[0], buf[len + 1]], [BASE as u32 - 1; 2]);
            }
            // The second quotient of BASE is one. Its neighbor becomes
            // BASE, forcing a repair through every following BASE-1.
            let mut out = vec![u32::MAX; len];
            for start in [0, 1, 3, 4, 7, 8].into_iter().filter(|&i| i < len) {
                coef.fill(BASE - 1);
                coef[start] = BASE;
                assert_eq!(carry(&mut out, &coef, 0, 0), 1);
                assert!(out[..start].iter().all(|&x| x == BASE as u32 - 1));
                assert!(out[start..].iter().all(|&x| x == 0));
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
        // The prefix fills every digit up to LOW_START. A short final addend
        // must ignore the stale digits left by the preceding full block.
        let mut last = vec![0xff; MAX_BYTES];
        last[MAX_BYTES - SMALL_MAX_BYTES..].fill(0);
        check_one(&last);
        last[MAX_BYTES - 1] = 1;
        check_one(&last);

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
        for na in 0..=KARATSUBA_THRESHOLD {
            for nb in 0..=KARATSUBA_THRESHOLD {
                let a: Vec<u32> = (0..na)
                    .map(|_| rng.next_u32() % (4 * BASE as u32))
                    .collect();
                let b: Vec<u32> = (0..nb)
                    .map(|_| rng.next_u32() % (4 * BASE as u32))
                    .collect();
                let mut want = vec![0u64; na + nb];
                poly_schoolbook_portable(&mut want, &a, &b);
                type Product = fn(&mut [u64], &[u32], &[u32]);
                let check = |name: &str, kernel: Product| {
                    let mut got = vec![u64::MAX; na + nb + 2];
                    kernel(&mut got[1..1 + na + nb], &a, &b);
                    assert_eq!(got[1..1 + na + nb], want, "{name} {na}x{nb}");
                    assert_eq!([got[0], got[1 + na + nb]], [u64::MAX; 2]);
                };
                check("sse2", poly_schoolbook_128);
                if crate::cpu::avx2() {
                    // SAFETY: AVX2 was detected.
                    check("avx2", |o, a, b| unsafe { avx2::product(o, a, b) });
                }
                if crate::cpu::avx512f() {
                    // SAFETY: AVX-512F was detected.
                    check("avx512f", |o, a, b| unsafe {
                        poly_schoolbook_avx512(o, a, b)
                    });
                }
            }
        }
    }
}
