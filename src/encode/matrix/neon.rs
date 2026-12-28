//! NEON kernels: digits, with the contract of `super::digits`, and the fixed-size column
//! sums and digits, with those of `fixed::portable::cols` and `fixed::portable::digits`,
//! and digits of carried columns.

use core::arch::aarch64::*;

use super::COL_BASE;
use super::fixed::{self, Table, words};
#[cfg(any(feature = "alloc", test, feature = "__internals", kani))]
use super::four_digits;
use crate::BufferTooSmall;
use crate::common::ALPHABET;
use crate::encode::max_encoded_len;

/// Fixed 32-byte encoding with NEON column sums and digit conversion.
pub(crate) fn encode_fixed_32(x: &[u8; 32], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    fixed::encode(x, output, |x, o| {
        fixed::chars(x, o, |x| cols(x, &fixed::TABLE_32), fixed_digits)
    })
}

/// Converts 64 big-endian bytes into 22 carried base-58^4 columns (indices 22..24 are
/// zero) with NEON column sums and segmented carry.
#[cfg(any(feature = "alloc", test, kani))]
pub(crate) fn columns_64(x: &[u8; 64]) -> [u32; 24] {
    let (t, r) = (cols(x, &fixed::TABLE_64), max_encoded_len(64).div_ceil(4));
    fixed::carry_split::<24, 4>(&t, r).unwrap_or_else(|| carry_cold(&t, r))
}

/// Fixed 64-byte encoding with the carry in four segments.
pub(crate) fn encode_fixed_64(x: &[u8; 64], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    fixed::encode(x, output, |x, o| {
        let (t, r) = (cols(x, &fixed::TABLE_64), max_encoded_len(64).div_ceil(4));
        let c = fixed::carry_split::<24, 4>(&t, r).unwrap_or_else(|| carry_cold(&t, r));
        column_digits(&c, o)
    })
}

/// Serial carry fallback, kept cold and out of line.
#[cold]
fn carry_cold(t: &[u64; 24], r: usize) -> [u32; 24] {
    fixed::carry_serial(t, r)
}

/// The column sums of `x`'s words, four columns per block: `umlal` on the low and high
/// halves of four table entries. A row that is zero in a block's upper two columns adds
/// to the lower two only.
#[inline(always)]
pub(super) fn cols<const N: usize, const W: usize, const C: usize>(
    x: &[u8; N],
    t: &Table<W, C>,
) -> [u64; C] {
    let w = words::<N, W>(x);
    // Opaque, so that the entries are loaded 4 at a time: as constants, each pair of them
    // took its own load.
    let rows = core::hint::black_box(&t.rows);
    let mut out = [0; C];
    for (b, o) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (low, full) = (t.start[4 * b], t.start[4 * b + 2]);
        // SAFETY: NEON is enabled at compile time (cfg on the module). The loads read 2 and
        // 4 table words, and the stores write the 4 columns of `o`.
        unsafe {
            let (mut lo, mut hi) = (vdupq_n_u64(0), vdupq_n_u64(0));
            // Zipped iterators made the historical 64-byte kernel probe 1.6x slower.
            for k in low..full {
                lo = vmlal_n_u32(lo, vld1_u32(rows[k][4 * b..][..2].as_ptr()), w[k]);
            }
            for k in full..W {
                let e = vld1q_u32(rows[k][4 * b..][..4].as_ptr());
                lo = vmlal_n_u32(lo, vget_low_u32(e), w[k]);
                hi = vmlal_high_n_u32(hi, e, w[k]);
            }
            vst1q_u64(o.as_mut_ptr(), lo);
            vst1q_u64(o.as_mut_ptr().add(2), hi);
        }
    }
    out
}

/// `ceil(2^36 / 3364)`: `(c * M) >> 36 = c / 3364` for every `c < 58^4`.
const DIV_3364: i32 = 20427907;
/// `ceil(2^18 / 58)`: `(x * M) >> 18 = x / 58` for every `x < 3364`.
const DIV_58: i16 = 4520;

/// The alphabet padded to 64 bytes for `tbl`.
const TABLE: [u8; 64] = {
    let mut t = [0; 64];
    let mut i = 0;
    while i < ALPHABET.len() {
        t[i] = ALPHABET[i];
        i += 1;
    }
    t
};

/// Reverses the order of four 4-byte groups.
const REVERSE: [u8; 16] = [12, 13, 14, 15, 8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3];

/// The characters of four columns below 58^4, given lowest first: the top column's first.
#[inline(always)]
fn chars(c: uint32x4_t, table: uint8x16x4_t, reverse: uint8x16_t) -> uint8x16_t {
    // SAFETY: NEON is enabled at compile time (cfg on the module).
    unsafe {
        // `(c * M) >> 31` (no saturation: both are positive), then `>> 5`.
        let q = vreinterpretq_u32_s32(vqdmulhq_s32(
            vreinterpretq_s32_u32(c),
            vdupq_n_s32(DIV_3364),
        ));
        let q = vshrq_n_u32::<5>(q);
        let r = vmlsq_n_u32(c, q, 3364);
        // u16 lanes: the two halves of each column, high half first.
        let x = vreinterpretq_s16_u32(vsliq_n_u32::<16>(q, r));
        let a = vshrq_n_u16::<3>(vreinterpretq_u16_s16(vqdmulhq_n_s16(x, DIV_58)));
        let b = vmlsq_n_u16(vreinterpretq_u16_s16(x), a, 58);
        // Bytes: each column's four digits, most significant first; lowest column first.
        let d = vreinterpretq_u8_u16(vsliq_n_u16::<8>(a, b));
        vqtbl1q_u8(vqtbl4q_u8(table, d), reverse)
    }
}

/// See `super::digits`.
#[cfg(any(feature = "cache", test, feature = "__internals", kani))]
pub(super) fn digits(cols: &[u64], out: &mut [[u8; 4]]) {
    assert_eq!(cols.len(), out.len());
    let n = cols.len();
    let (quads, rest) = (n / 4, n % 4);
    // SAFETY: NEON is enabled at compile time (cfg on the module). Step `g < quads` reads
    // `cols[n - 4 (g + 1)..n - 4 g]` and writes `out[4 g..4 g + 4]`: in bounds as
    // `out.len() == n`.
    unsafe {
        let table = vld1q_u8_x4(TABLE.as_ptr());
        let reverse = vld1q_u8(REVERSE.as_ptr());
        for g in 0..quads {
            let c = cols.as_ptr().add(n - 4 * (g + 1));
            // The low halves of the four columns, which are below 58^4.
            let lo = vreinterpretq_u32_u64(vld1q_u64(c));
            let hi = vreinterpretq_u32_u64(vld1q_u64(c.add(2)));
            let chars = chars(vuzp1q_u32(lo, hi), table, reverse);
            vst1q_u8(out.as_mut_ptr().add(4 * g).cast(), chars);
        }
    }
    for (o, &c) in out[4 * quads..].iter_mut().zip(cols[..rest].iter().rev()) {
        *o = four_digits(c);
    }
}

/// Format four columns into bytes from the three independent quotients.
/// For `q[j] = floor(c / 58^j)`, the digits are `q[j] - 58*q[j+1]`.
/// Packed least-significant first, these telescope into
/// `c + 198*(q[1] + 256*q[2] + 65536*q[3])`.
#[cfg(any(all(feature = "alloc", not(feature = "cache")), test, kani))]
#[inline(always)]
fn packed(c: uint32x4_t, table: uint8x16x4_t, reverse: uint8x16_t) -> uint8x16_t {
    const fn reciprocal(d: u64, bits: u32) -> i32 {
        // Rounding up adds less than c/2^bits < 1/d to the result.
        let scale = 1u64 << bits;
        assert!(COL_BASE * d < scale && scale.div_ceil(d) <= i32::MAX as u64);
        scale.div_ceil(d) as i32
    }
    // SAFETY: NEON is enabled at compile time. The three high multiplies
    // use positive signed operands so doubling cannot saturate. The low
    // 32 bits of the final sum hold four base-58 digits, each below 58.
    unsafe {
        let v = vreinterpretq_s32_u32(c);
        let q1 = vreinterpretq_u32_s32(vqdmulhq_n_s32(v, const { reciprocal(58, 31) }));
        let q2 = vshrq_n_u32::<5>(vreinterpretq_u32_s32(vqdmulhq_n_s32(
            v,
            const { reciprocal(58 * 58, 36) },
        )));
        let q3 = vshrq_n_u32::<11>(vreinterpretq_u32_s32(vqdmulhq_n_s32(
            v,
            const { reciprocal(58 * 58 * 58, 42) },
        )));
        let lo = vmlaq_n_u32(c, q1, 198);
        let hi = vmlaq_n_u32(lo, q2, 198 << 8);
        let d = vmlaq_n_u32(hi, q3, 198 << 16);
        vqtbl1q_u8(vqtbl4q_u8(table, vreinterpretq_u8_u32(d)), reverse)
    }
}

/// Like [`digits`], taking carried `u32` columns directly.
#[cfg(any(all(feature = "alloc", not(feature = "cache")), test, kani))]
pub(crate) fn digits_u32(cols: &[u32], out: &mut [[u8; 4]]) {
    assert_eq!(cols.len(), out.len());
    let n = cols.len();
    if n < 4 {
        for (o, &c) in out.iter_mut().zip(cols.iter().rev()) {
            *o = four_digits(u64::from(c));
        }
        return;
    }
    // SAFETY: NEON is enabled at compile time. The loop reads
    // cols[n-4-i..n-i] and writes out[i..i+4]. The final window overlaps
    // by at most three columns and writes the same bytes a second time.
    unsafe {
        let table = vld1q_u8_x4(TABLE.as_ptr());
        let reverse = vld1q_u8([15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0].as_ptr());
        let mut i = 0;
        loop {
            let v = vld1q_u32(cols.as_ptr().add(n - 4 - i));
            vst1q_u8(out.as_mut_ptr().add(i).cast(), packed(v, table, reverse));
            if i == n - 4 {
                break;
            }
            i = (i + 4).min(n - 4);
        }
    }
}

/// See `fixed::portable::digits`. Requires whole groups of four columns.
#[inline(always)]
pub(super) fn fixed_digits(t: &[u64], q: &[u32], out: &mut [[u8; 4]]) {
    let n = t.len();
    assert!(q.len() == n && out.len() == n && n.is_multiple_of(4));
    // SAFETY: NEON is enabled at compile time (cfg on the module). Step `g` reads `t` and
    // `q` at `n - 4 (g + 1)..n - 4 g` and writes `out[4 g..4 g + 4]`: in bounds by the
    // assert.
    unsafe {
        let table = vld1q_u8_x4(TABLE.as_ptr());
        let reverse = vld1q_u8(REVERSE.as_ptr());
        for g in 0..n / 4 {
            let i = n - 4 * (g + 1);
            let lo = vreinterpretq_u32_u64(vld1q_u64(t.as_ptr().add(i)));
            let hi = vreinterpretq_u32_u64(vld1q_u64(t.as_ptr().add(i + 2)));
            // `fixed::column` of the four, modulo 2^32.
            let q = vld1q_u32(q.as_ptr().add(i));
            let c = vmlsq_n_u32(vuzp1q_u32(lo, hi), q, COL_BASE as u32);
            vst1q_u8(out.as_mut_ptr().add(4 * g).cast(), chars(c, table, reverse));
        }
    }
}

/// The characters of the carried columns `c` (see `fixed::carry_split`), top first:
/// `out[i]` holds those of column `C - 1 - i`. Requires whole groups of four columns.
#[inline(always)]
pub(super) fn column_digits<const C: usize>(c: &[u32; C], out: &mut [[u8; 4]; C]) {
    const { assert!(C.is_multiple_of(4)) };
    // SAFETY: NEON is enabled at compile time (cfg on the module). Step `g` reads
    // `c[C - 4 (g + 1)..C - 4 g]` and writes `out[4 g..4 g + 4]`.
    unsafe {
        let table = vld1q_u8_x4(TABLE.as_ptr());
        let reverse = vld1q_u8(REVERSE.as_ptr());
        for g in 0..C / 4 {
            let v = vld1q_u32(c.as_ptr().add(C - 4 * (g + 1)));
            vst1q_u8(out.as_mut_ptr().add(4 * g).cast(), chars(v, table, reverse));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_scalar() {
        for n in [0, 1, 3, 4, 5, 8, 9, 100] {
            for start in [0, COL_BASE - 400, 1_000_003] {
                let cols: Vec<u64> = (0..n).map(|i| (start + 3 * i as u64) % COL_BASE).collect();
                let mut want = vec![[0; 4]; n];
                super::super::digits(&cols, &mut want);
                let mut got = vec![[0; 4]; n];
                digits(&cols, &mut got);
                assert_eq!(got, want, "{n} columns from {start}");
            }
        }
    }

    #[test]
    fn packed_columns() {
        let mut cols = [0u32; 16];
        let mut got = [[0xffu8; 4]; 18];
        for first in (0..COL_BASE as u32).step_by(16) {
            for (i, v) in cols.iter_mut().enumerate() {
                *v = first + i as u32;
            }
            digits_u32(&cols, &mut got[1..17]);
            for (&v, &bytes) in cols.iter().rev().zip(&got[1..17]) {
                assert_eq!(bytes, four_digits(u64::from(v)), "{v}");
            }
        }
        for len in 0..=16 {
            got.fill([0xff; 4]);
            digits_u32(&cols[..len], &mut got[1..1 + len]);
            for (&v, &bytes) in cols[..len].iter().rev().zip(&got[1..]) {
                assert_eq!(bytes, four_digits(u64::from(v)), "len={len}");
            }
            assert_eq!([got[0], got[1 + len]], [[0xff; 4]; 2]);
        }
    }

    /// Every column value, in groups of four.
    #[test]
    fn every_value() {
        let cols: Vec<u64> = (0..COL_BASE).collect();
        let mut got = vec![[0; 4]; cols.len()];
        digits(&cols, &mut got);
        for (o, &c) in got.iter().zip(cols.iter().rev()) {
            assert_eq!(*o, four_digits(c), "{c}");
        }
    }
}
