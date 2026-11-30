//! Plain-Rust fixed-size kernels and the reference kernels for tests.

use super::super::four_digits;
use super::{TABLE_32, Table, chars, column, encode, words};
use crate::BufferTooSmall;

/// Fixed 32-byte encoding with plain-Rust kernels.
///
/// # Errors
/// Returns [`BufferTooSmall`] if `out` cannot hold the encoded string.
pub fn encode_32_portable(x: &[u8; 32], out: &mut [u8]) -> Result<usize, BufferTooSmall> {
    encode(x, out, |x, o| chars(x, o, |x| cols(x, &TABLE_32), digits))
}

/// Fixed 64-byte encoding with plain-Rust kernels.
///
/// # Errors
/// Returns [`BufferTooSmall`] if `out` cannot hold the encoded string.
#[cfg(any(
    test,
    feature = "__internals",
    not(all(target_arch = "wasm32", target_feature = "simd128"))
))]
pub fn encode_64_portable(x: &[u8; 64], out: &mut [u8]) -> Result<usize, BufferTooSmall> {
    encode(x, out, |x, o| {
        chars(x, o, |x| cols(x, &super::TABLE_64), digits)
    })
}

/// Converts 64 big-endian bytes into 22 carried base-58^4 columns (indices 22..24 are
/// zero) using plain-Rust column sums and segmented carry.
#[cfg(any(
    test,
    kani,
    all(
        feature = "alloc",
        not(all(target_arch = "wasm32", target_feature = "simd128")),
        not(all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ))
    )
))]
pub(crate) fn columns_64_portable(x: &[u8; 64]) -> [u32; 24] {
    let t = cols(x, &super::TABLE_64);
    let r = crate::encode::max_encoded_len(64).div_ceil(4);
    match super::carry_split::<24, 4>(&t, r) {
        Some(c) => c,
        None => carry_cold(&t, r),
    }
}

#[cfg(any(
    test,
    kani,
    all(
        feature = "alloc",
        not(all(target_arch = "wasm32", target_feature = "simd128")),
        not(all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ))
    )
))]
#[cold]
fn carry_cold(t: &[u64; 24], r: usize) -> [u32; 24] {
    super::carry_serial(t, r)
}

/// The column sums `Σ w[k] rows[k][j]` of `x`'s words.
#[inline(always)]
pub(in crate::encode::matrix) fn cols<const N: usize, const W: usize, const C: usize>(
    x: &[u8; N],
    t: &Table<W, C>,
) -> [u64; C] {
    let w = words::<N, W>(x);
    core::array::from_fn(|j| {
        (t.start[j]..W)
            .map(|k| w[k] as u64 * t.rows[k][j] as u64)
            .sum()
    })
}

/// The characters of the carried columns (see [`super::carry`]), top first:
/// `out[i]` holds those of column `n - 1 - i`. Requires `t`, `q` and `out` of one length.
#[inline(always)]
pub(in crate::encode::matrix) fn digits(t: &[u64], q: &[u32], out: &mut [[u8; 4]]) {
    assert!(t.len() == q.len() && t.len() == out.len());
    for ((o, &t), &q) in out.iter_mut().zip(t.iter().rev()).zip(q.iter().rev()) {
        *o = four_digits(column(t, q) as u64);
    }
}
