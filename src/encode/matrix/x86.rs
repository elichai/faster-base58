//! The general encoder's AVX2 entry point, and AVX2 and AVX-512 VBMI kernels for the fixed
//! size of 64 bytes, which `fixed.rs` picks at run time: column sums, the carry in four
//! segments (`fixed::carry_split`), and digits that stay in registers until three stores
//! write the result. With VBMI the sums take eight columns per vector and `vpermb` maps and
//! shifts the characters.

use core::arch::x86_64::*;

#[cfg(test)]
use super::fixed::Table;
use super::fixed::{self, TABLE_64, words};
use crate::BufferTooSmall;
use crate::common::ALPHABET;
use crate::encode::max_encoded_len;

/// Ordinary 32-byte encoding uses scalar kernels: they beat AVX2 on measured Zen 5.
pub(crate) fn encode_fixed_32(x: &[u8; 32], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    fixed::portable::encode_32_portable(x, output)
}

/// Select VBMI, then AVX2, otherwise the scalar fixed-size encoder.
pub(crate) fn encode_fixed_64(x: &[u8; 64], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    if has_vbmi() {
        // SAFETY: the CPU has every feature checked by `has_vbmi`.
        return unsafe { encode_64_vbmi(x, output) };
    }
    if crate::cpu::avx2() {
        // SAFETY: the CPU has AVX2.
        return unsafe { encode_64(x, output) };
    }
    fixed::portable::encode_64_portable(x, output)
}

/// Converts 64 big-endian bytes into 22 carried base-58^4 columns (indices 22..24 are
/// zero) using AVX-512F, AVX2, or plain-Rust column sums and segmented carry.
#[cfg(any(feature = "alloc", test, kani))]
pub(crate) fn columns_64(x: &[u8; 64]) -> [u32; 24] {
    if crate::cpu::avx512f() {
        // SAFETY: the CPU has AVX-512F.
        return unsafe { columns_64_avx512(x) };
    }
    if crate::cpu::avx2() {
        // SAFETY: the CPU has AVX2.
        return unsafe { columns_64_avx2(x) };
    }
    fixed::portable::columns_64_portable(x)
}

/// Eight-column AVX-512F column sums expanded directly into `#[target_feature]` callers
/// so LLVM never outlines it with a 192-byte `[u64; 24]` return spill.
macro_rules! cols_512_body {
    ($x:expr, $t:expr, $N:expr, $W:expr, $C:expr) => {{
        let w = words::<$N, $W>($x);
        let t = $t;
        let mut out = [0u64; $C];
        let mut b = 0;
        while 8 * b < $C {
            let mut s = _mm512_setzero_si512();
            let first = t.start[8 * b];
            let mut r = first;
            while r < $W {
                let e = &t.rows[r][8 * b..][..8];
                // SAFETY: `e` holds 32 bytes; the load is unaligned.
                let e = _mm512_cvtepu32_epi64(unsafe { _mm256_loadu_si256(e.as_ptr().cast()) });
                s = _mm512_add_epi64(s, _mm512_mul_epu32(e, _mm512_set1_epi64(w[r] as i64)));
                r += 1;
            }
            // SAFETY: `8 * b + 8 <= C`, so 64 bytes at `out[8 * b]` are writable.
            unsafe { _mm512_storeu_si512(out.as_mut_ptr().add(8 * b).cast(), s) };
            b += 1;
        }
        out
    }};
}

/// Four-column AVX2 column sums expanded directly into `#[target_feature]` callers
/// (out of line, `encode_64` took 2.5% longer on Zen 5 with VBMI disabled).
macro_rules! cols_avx2_body {
    ($x:expr, $t:expr, $N:expr, $W:expr, $C:expr) => {{
        let w = words::<$N, $W>($x);
        let t = $t;
        let mut out = [0u64; $C];
        let mut b = 0;
        while 4 * b < $C {
            let mut s = _mm256_setzero_si256();
            let first = t.start[4 * b];
            let mut r = first;
            while r < $W {
                let e = &t.rows[r][4 * b..][..4];
                // SAFETY: `e` holds 16 bytes; the load is unaligned.
                let e = _mm256_cvtepu32_epi64(unsafe { _mm_loadu_si128(e.as_ptr().cast()) });
                // `vpmuludq` multiplies the low 32 bits of each lane.
                s = _mm256_add_epi64(s, _mm256_mul_epu32(e, _mm256_set1_epi64x(w[r] as i64)));
                r += 1;
            }
            // SAFETY: `4 * b + 4 <= C`, so 32 bytes at `out[4 * b]` are writable.
            unsafe { _mm256_storeu_si256(out.as_mut_ptr().add(4 * b).cast(), s) };
            b += 1;
        }
        out
    }};
}

#[cfg(any(feature = "alloc", test, kani))]
#[target_feature(enable = "avx512f")]
fn columns_64_avx512(x: &[u8; 64]) -> [u32; 24] {
    let t = cols_512_body!(x, &TABLE_64, 64, 16, 24);
    match fixed::carry_split::<24, 4>(&t, COLS_64) {
        Some(r) => r,
        None => carry_serial_cold(&t),
    }
}

#[cfg(any(feature = "alloc", test, kani))]
#[target_feature(enable = "avx2")]
fn columns_64_avx2(x: &[u8; 64]) -> [u32; 24] {
    let t = cols_avx2_body!(x, &TABLE_64, 64, 16, 24);
    match fixed::carry_split::<24, 4>(&t, COLS_64) {
        Some(r) => r,
        None => carry_serial_cold(&t),
    }
}

#[cfg(any(feature = "alloc", test, kani))]
#[cold]
fn carry_serial_cold(t: &[u64; 24]) -> [u32; 24] {
    fixed::carry_serial(t, COLS_64)
}

/// Columns that hold the value at 64 bytes: 88 characters.
const COLS_64: usize = max_encoded_len(64).div_ceil(4);

/// Whether the CPU runs [`encode_64_vbmi`].
pub(super) fn has_vbmi() -> bool {
    crate::cpu::vbmi()
}

/// `super::convert` with the AVX2 panel kernel.
#[cfg(any(feature = "cache", test, feature = "__internals", kani))]
#[target_feature(enable = "avx2")]
pub(super) fn convert_avx2<'a>(x: &[u8], scratch: &'a mut super::Scratch) -> &'a [u64] {
    super::convert_with(|a, w, d| crate::matrix::panel_avx2(a, w, d), x, scratch)
}

/// Fixed matrix encoding for 64 bytes with AVX2.
#[target_feature(enable = "avx2")]
pub(super) fn encode_64(x: &[u8; 64], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    let t = cols_avx2_body!(x, &TABLE_64, 64, 16, 24);
    // Vectors, not the array of carried columns: LLVM keeps an array that this path and
    // the fallback both write on the stack, and its vector loads from there do not get the
    // columns forwarded from the stores.
    let (c, zeros) = match fixed::carry_split::<24, 4>(&t, COLS_64) {
        Some(r) => (lanes(&r), zero_digits(&r)),
        None => carry_cold(&t),
    };
    // The 96 digits, top first: columns 23 to 16, 15 to 8, 7 to 0.
    let d = [group(c[0], c[1]), group(c[2], c[3]), group(c[4], c[5])];
    // '1' is the zero digit: drop the leading ones, then add one per leading zero byte.
    let n = fixed::leading_zeros(x) + 96 - zeros;
    let out = output.get_mut(..n).ok_or(BufferTooSmall)?;
    // `64 <= n <= 88` (`fixed::Table::check`), so the stores below are in `out` and the
    // last ends at `n`. The second overwrites the first one's excess.
    let skip = 96 - n;
    // Not `d.map`: its `core` code lacks this function's target features (see `ntt::avx512`).
    let [c0, c1, c2] = [alphabet(d[0]), alphabet(d[1]), alphabet(d[2])];
    store(out.first_chunk_mut().unwrap(), shift(c0, skip));
    store(out[32 - skip..].first_chunk_mut().unwrap(), c1);
    store(out[64 - skip..].first_chunk_mut().unwrap(), c2);
    Ok(n)
}

/// The columns where `fixed::carry_split` falls back.
#[cold]
#[target_feature(enable = "avx2")]
fn carry_cold(t: &[u64; 24]) -> ([__m256i; 6], usize) {
    let r = fixed::carry_serial(t, COLS_64);
    (lanes(&r), zero_digits(&r))
}

/// [`encode_64`] with AVX-512 VBMI: the column sums eight columns per vector
/// ([`cols_512`]), and the characters mapped by [`alphabet_vbmi`] and shifted by
/// [`shift_vbmi`]. The caller checks [`has_vbmi`].
#[target_feature(enable = "avx2,avx512f,avx512bw,avx512vl,avx512vbmi")]
pub(super) fn encode_64_vbmi(x: &[u8; 64], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    let t = cols_512_body!(x, &TABLE_64, 64, 16, 24);
    // Vectors, not the array of carried columns: see `encode_64`.
    let (c, zeros) = match fixed::carry_split::<24, 4>(&t, COLS_64) {
        Some(r) => (lanes(&r), zero_digits(&r)),
        None => carry_cold(&t),
    };
    // The 96 digits, top first, and their count as in `encode_64`.
    let d = [group(c[0], c[1]), group(c[2], c[3]), group(c[4], c[5])];
    let n = fixed::leading_zeros(x) + 96 - zeros;
    let out = output.get_mut(..n).ok_or(BufferTooSmall)?;
    // `64 <= n <= 88`: the stores are in `out`, as in `encode_64`.
    let skip = 96 - n;
    let [c0, c1, c2] = [
        alphabet_vbmi(d[0]),
        alphabet_vbmi(d[1]),
        alphabet_vbmi(d[2]),
    ];
    store(out.first_chunk_mut().unwrap(), shift_vbmi(c0, skip));
    store(out[32 - skip..].first_chunk_mut().unwrap(), c1);
    store(out[64 - skip..].first_chunk_mut().unwrap(), c2);
    Ok(n)
}

#[cfg(feature = "constant-time")]
#[target_feature(enable = "avx2")]
pub(super) fn encode_ct_32_avx2(x: &[u8; 32]) -> [u8; 44] {
    let t = cols_avx2_body!(x, &fixed::TABLE_32, 32, 8, 12);
    let r = fixed::carry_ct::<12, 11, 1>(&t);
    // Only the low 11 columns are live. Share the 64-byte encoder's
    // lane order and overlap the final store at the public offset 12.
    // A zero-extended input to the 64-byte encoder saved code space but
    // more than doubled the AVX2 latency here. Keep the shorter carry chain.
    let mut padded = [0; 24];
    padded[..12].copy_from_slice(&r);
    let c = lanes(&padded);
    let mut out = [0; 44];
    store(
        out.first_chunk_mut().unwrap(),
        shift(alphabet(group(c[2], c[3])), 20),
    );
    store(
        out[12..].first_chunk_mut().unwrap(),
        alphabet(group(c[4], c[5])),
    );
    out
}

// The numeric kernels and register-only alphabet maps are shared with the
// canonical encoder. Only the carry policy and output stores differ.
#[cfg(feature = "constant-time")]
pub(super) fn encode_ct_64(x: &[u8; 64]) -> [u8; 88] {
    if has_vbmi() {
        // SAFETY: the CPU has the features required by the VBMI wrapper.
        return unsafe { encode_ct_64_vbmi(x) };
    }
    if crate::cpu::avx2() {
        // SAFETY: the CPU has AVX2.
        return unsafe { encode_ct_64_avx2(x) };
    }
    fixed::ct_64_portable(x)
}

#[cfg(feature = "constant-time")]
#[target_feature(enable = "avx2")]
fn encode_ct_64_avx2(x: &[u8; 64]) -> [u8; 88] {
    let t = cols_avx2_body!(x, &TABLE_64, 64, 16, 24);
    let c = lanes(&fixed::carry_ct::<24, 22, 4>(&t));
    let d = [group(c[0], c[1]), group(c[2], c[3]), group(c[4], c[5])];
    let mut out = [0; 88];
    store(out.first_chunk_mut().unwrap(), shift(alphabet(d[0]), 8));
    store(out[24..].first_chunk_mut().unwrap(), alphabet(d[1]));
    store(out[56..].first_chunk_mut().unwrap(), alphabet(d[2]));
    out
}

#[cfg(feature = "constant-time")]
#[target_feature(enable = "avx2,avx512f,avx512bw,avx512vl,avx512vbmi")]
fn encode_ct_64_vbmi(x: &[u8; 64]) -> [u8; 88] {
    let t = cols_512_body!(x, &TABLE_64, 64, 16, 24);
    let c = lanes(&fixed::carry_ct::<24, 22, 4>(&t));
    let d = [group(c[0], c[1]), group(c[2], c[3]), group(c[4], c[5])];
    let mut out = [0; 88];
    store(
        out.first_chunk_mut().unwrap(),
        shift_vbmi(alphabet_vbmi(d[0]), 8),
    );
    store(out[24..].first_chunk_mut().unwrap(), alphabet_vbmi(d[1]));
    store(out[56..].first_chunk_mut().unwrap(), alphabet_vbmi(d[2]));
    out
}

/// The alphabet in two 32-byte halves, zero past its end.
const ALPHABET_64: [[u8; 32]; 2] = {
    let mut t = [[0; 32]; 2];
    let mut i = 0;
    while i < ALPHABET.len() {
        t[i / 32][i % 32] = ALPHABET[i];
        i += 1;
    }
    t
};

/// [`alphabet`] by one byte permute over the 64-byte table (`vpermi2b`; LLVM emits a
/// 512-bit `vpermb`).
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512vbmi")]
fn alphabet_vbmi(d: __m256i) -> __m256i {
    let [lo, hi] = &ALPHABET_64;
    // SAFETY: `lo` and `hi` hold 32 bytes; the loads are unaligned.
    let (lo, hi) = unsafe {
        (
            _mm256_loadu_si256(lo.as_ptr().cast()),
            _mm256_loadu_si256(hi.as_ptr().cast()),
        )
    };
    _mm256_permutex2var_epi8(lo, d, hi)
}

/// [`shift`] by one byte permute (`vpermb`).
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512vbmi")]
fn shift_vbmi(v: __m256i, n: usize) -> __m256i {
    #[rustfmt::skip]
    let iota = _mm256_setr_epi8(
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
    );
    // Indices past 31 wrap, into the unspecified bytes.
    _mm256_permutexvar_epi8(_mm256_add_epi8(iota, _mm256_set1_epi8(n as i8)), v)
}

/// [`cols`] with eight columns per AVX-512 vector.
#[cfg(test)]
#[target_feature(enable = "avx512f")]
fn cols_512<const N: usize, const W: usize, const C: usize>(
    x: &[u8; N],
    t: &Table<W, C>,
) -> [u64; C] {
    cols_512_body!(x, t, N, W, C)
}

/// The leading zero digits of the 96 digits of the carried columns `r`. Counted here and
/// not from the digit vectors (movemasks): with native flags on Zen 5 that took 66 ns
/// against 53 in the historical kernel comparison.
#[inline(always)]
fn zero_digits(r: &[u32; 24]) -> usize {
    let Some(j) = r.iter().rposition(|&c| c != 0) else {
        return 96;
    };
    let c = r[j];
    let digits = 1 + (c >= 58) as usize + (c >= 58 * 58) as usize + (c >= 58 * 58 * 58) as usize;
    4 * (24 - j) - digits
}

/// The carried columns `r` in the lanes [`group`] takes, top first.
#[target_feature(enable = "avx2")]
fn lanes(r: &[u32; 24]) -> [__m256i; 6] {
    let v =
        |a: usize, b, c, d| _mm256_setr_epi64x(r[a] as i64, r[b] as i64, r[c] as i64, r[d] as i64);
    [
        v(23, 22, 19, 18),
        v(21, 20, 17, 16),
        v(15, 14, 11, 10),
        v(13, 12, 9, 8),
        v(7, 6, 3, 2),
        v(5, 4, 1, 0),
    ]
}

#[target_feature(enable = "avx2")]
fn store(out: &mut [u8; 32], v: __m256i) {
    // SAFETY: `out` holds 32 bytes; the store is unaligned.
    unsafe { _mm256_storeu_si256(out.as_mut_ptr().cast(), v) };
}

/// The bytes of `v` from `n` on, `n <= 32`, followed by unspecified bytes.
#[target_feature(enable = "avx2")]
fn shift(v: __m256i, n: usize) -> __m256i {
    // Dword `i` is bytes `n..n + 4` of dwords `i + n / 4` and `i + n / 4 + 1`. Indices
    // past 7 wrap, into the unspecified bytes.
    let i = _mm256_set1_epi32(n as i32 / 4);
    let i = _mm256_add_epi32(_mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7), i);
    let lo = _mm256_permutevar8x32_epi32(v, i);
    let hi = _mm256_permutevar8x32_epi32(v, _mm256_add_epi32(i, _mm256_set1_epi32(1)));
    let bits = _mm256_set1_epi32(8 * (n % 4) as i32);
    // Shifts by 32 bits give zero.
    let hi = _mm256_sllv_epi32(hi, _mm256_sub_epi32(_mm256_set1_epi32(32), bits));
    _mm256_or_si256(_mm256_srlv_epi32(lo, bits), hi)
}

/// `ceil(2^36 / 3364)`: `(c * M) >> 36 = c / 3364` for every `c < 58^4`.
const DIV_3364: i64 = 20427907;
/// `ceil(2^18 / 58)`: `(x * M) >> 18 = x / 58` for every `x < 3364`.
const DIV_58: i16 = 4520;

/// The 32 digits, top first, of eight carried columns `j..j + 8`: `a` holds columns
/// `j + 7, j + 6, j + 3, j + 2` and `b` columns `j + 5, j + 4, j + 1, j`, one per 64-bit
/// lane. So 128-bit lane 0 has columns `j + 7` to `j + 4` and lane 1 the rest, and no step
/// crosses lanes.
#[target_feature(enable = "avx2")]
fn group(a: __m256i, b: __m256i) -> __m256i {
    let (a, b) = (digits(a), digits(b));
    // `b`'s digits to bytes 2, 3, 6 and 7 of each 64-bit lane, beside `a`'s.
    let d = _mm256_or_si256(a, _mm256_slli_epi64::<16>(b));
    #[rustfmt::skip]
    let order = _mm256_setr_epi8(
        0, 1, 4, 5, 8, 9, 12, 13, 2, 3, 6, 7, 10, 11, 14, 15,
        0, 1, 4, 5, 8, 9, 12, 13, 2, 3, 6, 7, 10, 11, 14, 15,
    );
    _mm256_shuffle_epi8(d, order)
}

/// The digits of four columns below 58^4, one per 64-bit lane: bytes 0, 1, 4 and 5 of
/// each lane, top first; the other bytes are zero.
#[target_feature(enable = "avx2")]
fn digits(c: __m256i) -> __m256i {
    let q = _mm256_srli_epi64::<36>(_mm256_mul_epu32(c, _mm256_set1_epi64x(DIV_3364)));
    let r = _mm256_sub_epi64(c, _mm256_mul_epu32(q, _mm256_set1_epi64x(3364)));
    // u16 lanes `q, 0, r, 0` per column, then `x / 58` and `x % 58` of each.
    let x = _mm256_or_si256(q, _mm256_slli_epi64::<32>(r));
    let a = _mm256_srli_epi16::<2>(_mm256_mulhi_epu16(x, _mm256_set1_epi16(DIV_58)));
    let b = _mm256_sub_epi16(x, _mm256_mullo_epi16(a, _mm256_set1_epi16(58)));
    _mm256_or_si256(a, _mm256_slli_epi16::<8>(b))
}

/// The characters of 32 digits below 58: `'1' + d`, plus the alphabet's gaps before
/// 'A' (7), 'J', 'P', 'a' (6) and 'm'.
#[target_feature(enable = "avx2")]
fn alphabet(d: __m256i) -> __m256i {
    // -1 where `d > n`.
    let gt = |n: i8| _mm256_cmpgt_epi8(d, _mm256_set1_epi8(n));
    let wide = _mm256_add_epi8(
        _mm256_and_si256(gt(8), _mm256_set1_epi8(7)),
        _mm256_and_si256(gt(32), _mm256_set1_epi8(6)),
    );
    let narrow = _mm256_add_epi8(_mm256_add_epi8(gt(16), gt(21)), gt(43));
    let base = _mm256_add_epi8(d, _mm256_set1_epi8(b'1' as i8));
    _mm256_sub_epi8(_mm256_add_epi8(base, wide), narrow)
}

/// The column sums of `x`'s words, four columns per block, with the contract of
/// `fixed::portable::cols`.
#[cfg(test)]
#[target_feature(enable = "avx2")]
fn cols<const N: usize, const W: usize, const C: usize>(x: &[u8; N], t: &Table<W, C>) -> [u64; C] {
    cols_avx2_body!(x, t, N, W, C)
}

#[cfg(test)]
mod tests {
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    use super::super::COL_BASE;
    use super::super::fixed::TABLE_32;
    use super::super::four_digits;
    use super::*;
    use crate::common::ALPHABET;

    fn avx2() -> bool {
        let yes = crate::cpu::avx2();
        if !yes {
            eprintln!("no AVX2 on this CPU: AVX2 kernels not run");
        }
        yes
    }

    fn vbmi() -> bool {
        let yes = has_vbmi();
        if !yes {
            eprintln!("no AVX-512 VBMI on this CPU: VBMI kernels not run");
        }
        yes
    }

    #[cfg(feature = "constant-time")]
    #[test]
    fn ct_backends_match_padded_reference() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(58);
        let mut inputs = fixed::split_fallbacks(&mut rng, 4, 16);
        inputs.extend([[0; 64], [255; 64]]);
        inputs.extend((0..256).map(|_| core::array::from_fn(|_| rng.next_u32() as u8)));
        for x in inputs {
            let text = bs58::encode(x).into_vec();
            let mut expected = [b'1'; 88];
            expected[88 - text.len()..].copy_from_slice(&text);
            assert_eq!(fixed::ct_64_portable(&x), expected);
            if crate::cpu::avx2() {
                let short = x.first_chunk::<32>().unwrap();
                let text = bs58::encode(short).into_vec();
                let mut padded = [b'1'; 44];
                padded[44 - text.len()..].copy_from_slice(&text);
                // SAFETY: AVX2 detected above.
                assert_eq!(unsafe { encode_ct_32_avx2(short) }, padded);
                // SAFETY: AVX2 detected above.
                assert_eq!(unsafe { encode_ct_64_avx2(&x) }, expected);
            }
            if has_vbmi() {
                // SAFETY: the same feature check guards production dispatch.
                assert_eq!(unsafe { encode_ct_64_vbmi(&x) }, expected);
            }
        }
    }

    #[test]
    fn cols_match_portable() {
        if !avx2() {
            return;
        }
        let wide = crate::cpu::avx512f();
        if !wide {
            assert!(
                std::env::var_os("BASE58_REQUIRE_IFMA").is_none(),
                "no AVX-512F"
            );
            eprintln!("no AVX-512F on this CPU: cols_512 not run");
        }
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(45);
        let mut inputs: Vec<[u8; 64]> = [0, 1, 0x80, 0xFF].map(|b| [b; 64]).to_vec();
        inputs.extend((0..1000).map(|_| core::array::from_fn(|_| rng.next_u32() as u8)));
        for x in &inputs {
            let half: &[u8; 32] = x[..32].try_into().unwrap();
            // SAFETY: the CPU has AVX2, and AVX-512F where `wide`.
            unsafe {
                assert_eq!(
                    cols(x, &TABLE_64),
                    fixed::portable::cols(x, &TABLE_64),
                    "{x:?}"
                );
                assert_eq!(
                    cols(half, &TABLE_32),
                    fixed::portable::cols(half, &TABLE_32),
                    "{x:?}"
                );
                if wide {
                    assert_eq!(
                        cols_512(x, &TABLE_64),
                        fixed::portable::cols(x, &TABLE_64),
                        "{x:?}"
                    );
                }
            }
        }
    }

    /// Every column value below 58^4, in all four lanes, against the scalar kernel.
    #[test]
    fn digits_every_value() {
        if !avx2() {
            return;
        }
        let mut lanes = [0u64; 4];
        for c in 0..COL_BASE {
            lanes[c as usize % 4] = c;
            if c % 4 != 3 && c != COL_BASE - 1 {
                continue;
            }
            // SAFETY: the CPU has AVX2; the loads and stores are unaligned, 32 bytes.
            let got: [[u8; 8]; 4] = unsafe {
                let d = digits(_mm256_loadu_si256(lanes.as_ptr().cast()));
                core::mem::transmute(d)
            };
            for (l, (&c, g)) in lanes.iter().zip(got).enumerate() {
                let digit = |ch| ALPHABET.iter().position(|&a| a == ch).unwrap() as u8;
                let want = four_digits(c).map(digit);
                assert_eq!([g[0], g[1], g[4], g[5]], want, "{c} in lane {l}");
                assert_eq!([g[2], g[3], g[6], g[7]], [0; 4], "{c} in lane {l}");
            }
        }
    }

    /// Every digit through each alphabet kernel, at every byte.
    #[test]
    fn alphabet_every_digit() {
        if !avx2() {
            return;
        }
        type Map = unsafe fn(__m256i) -> __m256i;
        let mut kernels: Vec<(&str, Map)> = vec![("alphabet", alphabet)];
        if vbmi() {
            kernels.push(("alphabet_vbmi", alphabet_vbmi));
        }
        for (name, f) in kernels {
            for first in 0..58u8 {
                let d: [u8; 32] = core::array::from_fn(|i| (first + i as u8) % 58);
                // SAFETY: the CPU has the kernel's features.
                let got: [u8; 32] = unsafe {
                    core::mem::transmute(f(core::mem::transmute::<[u8; 32], __m256i>(d)))
                };
                let want = d.map(|d| ALPHABET[d as usize]);
                assert_eq!(got, want, "{name}");
            }
        }
    }

    #[test]
    fn shift_every_count() {
        if !avx2() {
            return;
        }
        type Shift = unsafe fn(__m256i, usize) -> __m256i;
        let mut kernels: Vec<(&str, Shift)> = vec![("shift", shift)];
        if vbmi() {
            kernels.push(("shift_vbmi", shift_vbmi));
        }
        let v: [u8; 32] = core::array::from_fn(|i| i as u8 + 100);
        for (name, f) in kernels {
            for n in 0..=32 {
                // SAFETY: the CPU has the kernel's features.
                let got: [u8; 32] = unsafe {
                    core::mem::transmute(f(core::mem::transmute::<[u8; 32], __m256i>(v), n))
                };
                assert_eq!(got[..32 - n], v[n..], "{name}: shift by {n}");
            }
        }
    }

    /// `encode_64` and `encode_64_vbmi` against bs58: random inputs, every count of leading
    /// zero bytes, all 0xFF, inputs that take the serial fallback; into an ample buffer
    /// (nothing written past the result), an exact one and one a byte short (nothing
    /// written).
    #[test]
    fn encode_64_matches_bs58() {
        if !avx2() {
            return;
        }
        type Encode = unsafe fn(&[u8; 64], &mut [u8]) -> Result<usize, BufferTooSmall>;
        let mut kernels: Vec<(&str, Encode)> = vec![("encode_64", encode_64)];
        if vbmi() {
            kernels.push(("encode_64_vbmi", encode_64_vbmi));
        }
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(46);
        let mut random = || -> [u8; 64] { core::array::from_fn(|_| rng.next_u32() as u8) };
        let mut inputs: Vec<[u8; 64]> = (0..3000).map(|_| random()).collect();
        for zeros in 0..=64 {
            let mut x = random();
            x[..zeros].fill(0);
            if zeros < 64 {
                x[zeros] = x[zeros].max(1);
                inputs.push(x);
                x[zeros] = 1;
                x[zeros + 1..].fill(0);
            }
            inputs.push(x);
        }
        inputs.extend([0x80, 0xFF].map(|b| [b; 64]));
        inputs.extend(fixed::split_fallbacks(&mut rng, 4, 20));
        for (name, f) in kernels {
            // SAFETY: the CPU has the kernel's features.
            let f = |x, o: &mut [u8]| unsafe { f(x, o) };
            for x in &inputs {
                let want = bs58::encode(x).into_vec();
                let at = format!("{name}: {x:?}");
                let mut out = vec![0xAA; want.len() + 40];
                assert_eq!(f(x, &mut out), Ok(want.len()), "{at}");
                assert!(out[..want.len()] == want[..], "{at}");
                let past = out[want.len()..].iter().any(|&b| b != 0xAA);
                assert!(!past, "{at}: wrote past the result");
                assert_eq!(f(x, &mut out[..want.len()]), Ok(want.len()), "{at}: exact");
                let mut short = vec![0xAA; want.len() - 1];
                assert_eq!(f(x, &mut short), Err(BufferTooSmall), "{at}: short");
                assert!(
                    short.iter().all(|&b| b == 0xAA),
                    "{at}: wrote into a short buffer"
                );
            }
        }
    }
}
