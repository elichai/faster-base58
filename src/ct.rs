//! Experimental fixed-work conversions for 32- and 64-byte values.
//!
//! Enable the `constant-time` feature to use this module. It requires neither
//! `std` nor `alloc`. Start with [`crate::Base58::constant_time`].
//! All conversions use the same Bitcoin alphabet as
//! [`Base58::bitcoin()`](crate::Base58::bitcoin), without a version or checksum.
//!
//! # Which representation should I use?
//!
//! The [ordinary encoder](crate::Base58::encode) preserves the byte string.
//! It emits one `1` per leading zero byte, then the Base58 digits of the
//! remaining value. The encoded length varies with the input.
//!
//! `ct.encode(&bytes).padded()` interprets the bytes as an unsigned big-endian
//! integer and pads its digits on the left with `1` to exactly 44 or 88 ASCII
//! bytes, respectively. The field width determines the decoded byte count.
//! An ordinary decoder counts *every* leading `1` as a zero byte, so sending
//! the entire field can add zero bytes to the result.
//!
//! To send ordinary Base58, use `ct.encode(&bytes).canonical()`.
//! [`Canonical::padded`] gives the full numeric field. [`Canonical::expose_bytes`]
//! gives just the canonical suffix, including the `1`s that represent actual
//! leading zero bytes. Use it only when the length may be revealed.
//!
//! # Decoding
//!
//! Choose `N = 32` or `N = 64`. All decoders require Bitcoin Base58 characters
//! and a value that fits in 256 or 512 bits, respectively.
//! They return 32 or 64 big-endian bytes,
//! including any leading zeros.
//!
//! * `ct.decode::<N>(text).padded()` requires fields of exactly 44 or 88 ASCII bytes.
//!   Leading `1`s contribute zero to the number. These functions do not check
//!   whether the full field is a canonical encoding of the returned bytes.
//! * `ct.decode::<N>(text).canonical()` accepts ordinary Base58
//!   slices, including shorter strings. The input must be 32–44 or 64–88
//!   characters **and** decode to exactly 32 or 64 bytes under ordinary rules.
//!   Adding or removing a leading `1` changes that byte count.
//! * `ct.decode::<N>(text).padded_canonical(len)` takes a full field
//!   and a claimed canonical length. It checks that length against the
//!   number of significant digits plus the decoded leading zero bytes.
//!
//! The [ordinary decoder](crate::Base58::decode) reports [`crate::Error`] on
//! failure. Here a [`CtOption`] carries a single validity flag covering invalid
//! characters, overflow and any applicable length checks. Keep
//! [`CtOption::is_some`] as a [`Choice`] while validity is secret. An invalid
//! result has no usable decoded value. Once validity may be revealed, use
//! [`CtOption::into_option`] and handle `None`.
//!
//! # Example
//!
//! The lengths and validity in this example are public.
//!
//! ```
//! use faster_base58::Base58;
//!
//! let ordinary = Base58::bitcoin();
//! let ct = ordinary.constant_time().unwrap();
//! let bytes = [0u8; 32];
//! let field = ct.encode(&bytes).padded();
//! assert_eq!(field, [b'1'; 44]);
//! assert_eq!(ct.decode::<32>(&field).padded().into_option(), Some(bytes));
//! assert_eq!(ordinary.decode(field).into_array::<44>()?, [0; 44]);
//!
//! let mut buf = [0; 44];
//! let text = ordinary.encode(bytes).onto(&mut buf)?;
//! assert_eq!(text.as_bytes(), &[b'1'; 32]);
//! assert_eq!(ct.decode::<32>(text.as_bytes()).canonical().into_option(), Some(bytes));
//! assert!(ct.decode::<32>(&field).canonical().into_option().is_none());
//! assert_eq!(ct.decode::<32>(&field).padded_canonical(32).into_option(), Some(bytes));
//!
//! let canonical = ct.encode(&bytes).canonical();
//! assert_eq!(ordinary.decode(canonical.expose_bytes()).into_array::<32>()?, bytes);
//! # Ok::<(), faster_base58::Error>(())
//! ```
//!
//! # Timing scope
//!
//! The selected width, CPU capabilities and input slice lengths are public.
//! Slice decoders can reject an out-of-range length immediately.
//! For a given width, CPU and slice length, the conversion aims to keep
//! control flow and memory addresses independent of the payload, validity
//! and claimed or computed canonical length. Use the padded interface when
//! the canonical length must remain secret.
//! [`Canonical::expose_len`] reveals it, and [`Canonical::expose_bytes`] also
//! uses it as an offset. Branching on validity reveals that bit. The ordinary
//! API makes no constant-time promise, even with a fixed-size output array.
//!
//! This design requires review of compiler output and instruction timing for
//! each target and toolchain, especially Wasm and 32-bit targets. It provides
//! no universal timing guarantee, temporary zeroization or power/EM protection.
//! See `docs/constant-time.md` in the repository for verification guidance.

pub use ctutils::{Choice, CtOption};

use crate::encode::matrix::fixed;

/// `Base58Check` framing is unsupported by the fixed-work kernels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnsupportedCheck;

impl core::fmt::Display for UnsupportedCheck {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("constant-time Base58 does not support checksums or versions")
    }
}

impl core::error::Error for UnsupportedCheck {}

/// Reusable configuration from [`Base58::constant_time`](crate::Base58::constant_time).
#[derive(Clone, Copy, Debug)]
pub struct ConstantTime(());

impl ConstantTime {
    pub(crate) const fn bitcoin() -> Self {
        Self(())
    }

    /// Borrow 32 or 64 bytes. Finish with `.padded()` or `.canonical()`.
    ///
    /// ```compile_fail
    /// let ct = faster_base58::Base58::bitcoin().constant_time().unwrap();
    /// ct.encode(&[0; 31]).padded();
    /// ```
    #[inline]
    pub const fn encode<const N: usize>(self, input: &[u8; N]) -> EncodeInput<'_, N> {
        EncodeInput(input)
    }

    /// Select the decoded byte count (`32` or `64`). The slice length is public.
    /// Finish with `.padded()`, `.canonical()` or `.padded_canonical(len)`.
    #[inline]
    pub const fn decode<const N: usize>(self, input: &[u8]) -> DecodeInput<'_, N> {
        DecodeInput(input)
    }
}

/// A borrowed payload. Only the supported widths have terminal methods.
#[must_use]
pub struct EncodeInput<'a, const N: usize>(&'a [u8; N]);

/// Borrowed text with a requested output width of `N` bytes.
#[must_use]
pub struct DecodeInput<'a, const N: usize>(&'a [u8]);

#[cfg(any(
    test,
    not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))
))]
#[inline(always)]
fn digit_to_ascii(d: u8) -> u8 {
    let ge = |n| Choice::from_u8_le(n, d).to_u8();
    b'1'.wrapping_add(d)
        .wrapping_add(7 * ge(9))
        .wrapping_add(ge(17))
        .wrapping_add(ge(22))
        .wrapping_add(6 * ge(33))
        .wrapping_add(ge(44))
}

#[cfg(any(
    test,
    not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))
))]
#[inline(always)]
pub(crate) fn four_digits(c: u32) -> [u8; 4] {
    #[cfg(target_arch = "wasm32")]
    {
        let (hi, lo) = split::<3364>(u64::from(c));
        let (a, b) = split::<58>(hi);
        let (d, e) = split::<58>(u64::from(lo));
        [a as u8, b as u8, d as u8, e as u8].map(digit_to_ascii)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (hi, lo) = (c / 3364, c % 3364);
        [
            digit_to_ascii((hi / 58) as u8),
            digit_to_ascii((hi % 58) as u8),
            digit_to_ascii((lo / 58) as u8),
            digit_to_ascii((lo % 58) as u8),
        ]
    }
}

/// Wasm retains integer division even with a constant divisor. With M = 2^64,
/// r = floor((M-1)/D) satisfies 0 < M/D - r <= 1. For v < M the high
/// half of v*r therefore underestimates floor(v/D) by at most one.
/// q*D <= v and the residual is below 2*D. One correction suffices.
#[cfg(any(target_arch = "wasm32", test))]
#[inline(always)]
pub(crate) fn split<const D: u64>(v: u64) -> (u64, u32) {
    const { assert!(D > 1 && D <= u32::MAX as u64) };
    let r = const { u64::MAX / D };
    let q = (u128::from(v).wrapping_mul(u128::from(r)) >> 64) as u64;
    let rem = v.wrapping_sub(q.wrapping_mul(D));
    let extra = u64::from((!Choice::from_u64_lt(rem, D)).to_u8());
    (
        q.wrapping_add(extra),
        rem.wrapping_sub(extra.wrapping_mul(D)) as u32,
    )
}

/// Append a public-width group. For any u64 carry and limb,
/// (2^64 - 1) * scale + carry fits u128. Record every dropped high word.
#[inline(always)]
fn append(limbs: &mut [u64], scale: u64, mut carry: u64) -> u64 {
    for limb in limbs {
        let v = u128::from(*limb)
            .wrapping_mul(u128::from(scale))
            .wrapping_add(u128::from(carry));
        *limb = v as u64;
        carry = (v >> 64) as u64;
    }
    carry
}

/// Eight independent byte lanes. A set high bit prevents cross-lane
/// borrow for thresholds in 0..128. Non-ASCII bytes are always invalid.
#[inline(always)]
fn packed(bytes: &[u8; 8]) -> (u64, u64) {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = ONES * 128;
    let raw = u64::from_le_bytes(*bytes);
    let ge = |n: u8| (raw | HIGH).wrapping_sub(ONES * n as u64) & HIGH;
    let span = |a, b| ge(a) ^ ge(b);
    let valid = span(b'1', b':')
        | span(b'A', b'I')
        | span(b'J', b'O')
        | span(b'P', b'[')
        | span(b'a', b'l')
        | span(b'm', b'{');
    let bad = (raw | !valid) & HIGH;
    // Force the high bits before subtracting offsets (at most 65).
    let offset = ONES * 49
        + (ge(b'A') >> 7) * 7
        + (ge(b'J') >> 7)
        + (ge(b'P') >> 7)
        + (ge(b'a') >> 7) * 6
        + (ge(b'm') >> 7);
    let digits = (raw | HIGH).wrapping_sub(offset) & !HIGH;
    // Even invalid lanes are at most 127. A pair fits u16 and a
    // quartet fits u32, so the packed multiply-adds cannot overlap.
    const PAIR: u64 = 0x00ff_00ff_00ff_00ff;
    const QUAD: u64 = 0x0000_ffff_0000_ffff;
    let pairs = (digits & PAIR) * 58 + ((digits >> 8) & PAIR);
    let quads = (pairs & QUAD) * 3364 + ((pairs >> 16) & QUAD);
    ((quads as u32 as u64) * 58u64.pow(4) + (quads >> 32), bad)
}

#[inline(always)]
fn scalar(input: &[u8], limbs: &mut [u64]) -> Choice {
    let (head, tail) = input.as_rchunks::<8>();
    let mut bad = 0;
    if !head.is_empty() {
        let mut padded = [b'1'; 8];
        padded[8 - head.len()..].copy_from_slice(head);
        (limbs[0], bad) = packed(&padded);
    }
    for chunk in tail {
        let (value, invalid) = packed(chunk);
        bad |= invalid | append(limbs, 58u64.pow(8), value);
    }
    !Choice::from_u64_nz(bad)
}

#[cfg(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ),
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
fn grouped(input: &[u8], limbs: &mut [u64]) -> Choice {
    // Each parser writes complete panels, including a left-padded tail.
    // Up to 88 bytes need at most 24 groups across all backends.
    if input.len() > 88 {
        return scalar(input, limbs);
    }
    let mut groups = [0u32; 24];
    #[cfg(target_arch = "x86_64")]
    let ok = if cfg!(vbmi_decode) && crate::cpu::vbmi() {
        // SAFETY: the existing VBMI check includes AVX-512F and BW.
        unsafe { crate::parse_vbmi::parse(input, &mut groups) }
    } else if crate::cpu::avx2() {
        // SAFETY: AVX2 was detected above.
        unsafe { crate::parse_x86::parse_avx2(input, &mut groups) }
    } else if crate::cpu::sse41() {
        // SAFETY: SSE4.1 includes the SSSE3 shuffles used by this parser.
        unsafe { crate::parse_x86::parse_sse41(input, &mut groups) }
    } else {
        return scalar(input, limbs);
    };
    #[cfg(not(target_arch = "x86_64"))]
    let ok = crate::parse_simd::parse(input, &mut groups);
    let valid = Choice::from_u8_lsb(ok as u8);
    let mut overflow = 0;
    // Combine two groups per Horner step. Even arbitrary u32 parser
    // outputs fit because (58^4 + 1) * (2^32 - 1) < 2^64.
    const B: u64 = 58u64.pow(4);
    for &[lo, hi] in groups.as_chunks::<2>().0[..input.len().div_ceil(8)]
        .iter()
        .rev()
    {
        let chunk = u64::from(hi).wrapping_mul(B).wrapping_add(u64::from(lo));
        overflow |= append(limbs, B * B, chunk);
    }
    valid & !Choice::from_u64_nz(overflow)
}

/// All prefixes are nonnegative. Once a prefix overflows, appending
/// digits cannot bring the true result back into range.
#[inline(always)]
fn decode<const N: usize, const W: usize>(input: &[u8]) -> ([u8; N], Choice) {
    const { assert!(N == 8 * W && W > 0) };
    let mut limbs = [0u64; W];
    let valid = core::cfg_select! {
        any(
            all(target_arch = "x86_64", target_feature = "sse2"),
            all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
            all(target_arch = "wasm32", target_feature = "simd128")
        ) => { grouped(input, &mut limbs) }
        _ => { scalar(input, &mut limbs) }
    };
    let mut bytes = [0; N];
    for (out, limb) in bytes
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(limbs.into_iter().rev())
    {
        *out = limb.to_be_bytes();
    }
    (bytes, valid)
}

#[inline(always)]
fn prefix(input: &[u8], byte: u8) -> u8 {
    let mut active = Choice::TRUE;
    let mut count = 0u8;
    for &c in input {
        active &= Choice::from_u8_eq(c, byte);
        count = count.wrapping_add(active.to_u8());
    }
    count
}

#[inline(always)]
fn canonical_len(input: &[u8], padded: &[u8]) -> u8 {
    (padded.len() as u8)
        .wrapping_sub(prefix(padded, b'1'))
        .wrapping_add(prefix(input, 0))
}

/// Fixed-size storage of a canonical Bitcoin Base58 string, right-aligned.
/// The actual length is confidential until explicitly exposed.
#[derive(Clone, Copy)]
pub struct Canonical<const L: usize> {
    padded: [u8; L],
    len: u8,
}

impl<const L: usize> Canonical<L> {
    /// The entire left-padded numeric representation (fixed-size).
    #[must_use]
    pub const fn padded(&self) -> &[u8; L] {
        &self.padded
    }

    /// Reveal the canonical length. Not part of the constant-time contract.
    #[must_use]
    pub const fn expose_len(&self) -> u8 {
        self.len
    }

    /// Reveal the canonical suffix and its length; uses a secret-derived offset.
    /// Not part of the constant-time contract.
    #[must_use]
    pub fn expose_bytes(&self) -> &[u8] {
        &self.padded[L - usize::from(self.len)..]
    }
}

// Keep the byte, character and limb counts together. Each terminal calls
// the fixed kernel directly, without the ordinary variable-length selector.
macro_rules! width {
    ($n:literal, $l:literal, $words:literal, $encode:ident) => {
        impl EncodeInput<'_, $n> {
            /// Encode the integer, left-padded with `1` to the full field width.
            #[must_use]
            pub fn padded(self) -> [u8; $l] {
                fixed::$encode(self.0)
            }

            /// Compute ordinary Base58 while keeping its length private.
            #[must_use]
            pub fn canonical(self) -> Canonical<$l> {
                let input = self.0;
                let padded = self.padded();
                Canonical {
                    len: canonical_len(input, &padded),
                    padded,
                }
            }
        }

        impl DecodeInput<'_, $n> {
            /// Decode a full numeric field. Reject wrong width, invalid bytes
            /// and overflow. Extra leading ones are numeric padding.
            #[must_use]
            #[inline]
            pub fn padded(self) -> CtOption<[u8; $n]> {
                // Keep one copy of the fixed kernel across calling crates.
                fn numeric(field: &[u8; $l]) -> CtOption<[u8; $n]> {
                    let (bytes, valid) = decode::<$n, $words>(field);
                    CtOption::new(bytes, valid)
                }
                match self.0.try_into() {
                    Ok(field) => numeric(field),
                    Err(_) => CtOption::new([0; $n], Choice::FALSE),
                }
            }

            /// Decode a full field and validate its claimed canonical length.
            /// The length may be secret and is used only in a masked comparison.
            #[must_use]
            pub fn padded_canonical(self, len: u8) -> CtOption<[u8; $n]> {
                if self.0.len() != $l {
                    return CtOption::new([0; $n], Choice::FALSE);
                }
                // CtOption::filter always evaluates the predicate and ANDs its
                // Choice into validity. Reuse the numeric kernel even on error.
                let field = self.0;
                self.padded()
                    .filter(|bytes| Choice::from_u8_eq(len, canonical_len(bytes, field)))
            }

            /// Decode ordinary Base58 of public length. Require exactly the
            /// requested number of decoded bytes, counting leading zero bytes.
            #[must_use]
            pub fn canonical(self) -> CtOption<[u8; $n]> {
                let len = self.0.len();
                if !($n..=$l).contains(&len) {
                    return CtOption::new([0; $n], Choice::FALSE);
                }
                let mut padded = [b'1'; $l];
                padded[$l - len..].copy_from_slice(self.0);
                DecodeInput::<$n>(&padded).padded_canonical(len as u8)
            }
        }
    };
}

width!(32, 44, 4, encode_ct_32);
width!(64, 88, 8, encode_ct_64);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{ALPHABET, DIGITS};

    #[test]
    fn reciprocal_boundaries() {
        fn check<const D: u64>() {
            let mut x = 58u64;
            for _ in 0..4096 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                let multiple = x - x % D;
                for v in [
                    x,
                    multiple.wrapping_sub(1),
                    multiple,
                    multiple + 1,
                    u64::MAX,
                    0,
                    D - 1,
                    D,
                ] {
                    assert_eq!(split::<D>(v), (v / D, (v % D) as u32));
                }
            }
        }
        check::<58>();
        check::<3364>();
        check::<{ 58u64.pow(4) }>();
        check::<{ 58u64.pow(5) }>();
    }

    #[test]
    fn alphabet_exhaustive() {
        for (i, &c) in ALPHABET.iter().enumerate() {
            assert_eq!(digit_to_ascii(i as u8), c);
        }
        for pos in 0..8 {
            for c in 0..=u8::MAX {
                let mut block = [b'1'; 8];
                block[pos] = c;
                let (value, bad) = packed(&block);
                let digit = DIGITS[c as usize];
                assert_eq!(bad == 0, digit != 0xff);
                if digit != 0xff {
                    assert_eq!(value, u64::from(digit) * 58u64.pow(7 - pos as u32));
                }
            }
        }
    }

    // Exercise SSE4.1 even when the host normally picks AVX2.
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    #[test]
    fn sse41_groups_and_validity() {
        if !crate::cpu::sse41() {
            return;
        }
        let mut text = [b'1'; 33];
        for len in [1, 15, 16, 17, 31, 32, 33] {
            for pos in 0..len {
                for c in 0..=u8::MAX {
                    text[pos] = c;
                    let mut groups = [0; 12];
                    // SAFETY: SSE4.1 was detected above.
                    let ok = unsafe { crate::parse_x86::parse_sse41(&text[..len], &mut groups) };
                    let digit = DIGITS[c as usize];
                    assert_eq!(ok, digit != 0xff);
                    if ok {
                        let mut expected = [0; 12];
                        let i = len - 1 - pos;
                        expected[i / 4] = u32::from(digit) * 58u32.pow((i % 4) as u32);
                        assert_eq!(groups, expected);
                    }
                }
                text[pos] = b'1';
            }
        }
    }

    #[test]
    fn packed_matches_dispatch_with_partial_blocks() {
        let mut text = [b'1'; 88];
        for len in 0..=88 {
            for i in 0..58 {
                for (j, c) in text[..len].iter_mut().enumerate() {
                    *c = ALPHABET[(i + 17 * j) % 58];
                }
                let mut limbs = [0; 8];
                let valid = scalar(&text[..len], &mut limbs);
                let (bytes, ok) = decode::<64, 8>(&text[..len]);
                assert_eq!(bool::from(valid), bool::from(ok));
                for (d, chunk) in limbs.iter().zip(bytes.as_chunks::<8>().0.iter().rev()) {
                    assert_eq!(&d.to_be_bytes(), chunk);
                }
            }
        }
    }

    #[test]
    fn every_column() {
        for c in 0..58u32.pow(4) {
            let expected = &crate::encode::matrix::CHAR_PAIRS;
            let [a, b] = expected[(c / 3364) as usize];
            let [d, e] = expected[(c % 3364) as usize];
            assert_eq!(four_digits(c), [a, b, d, e]);
        }
    }

    #[test]
    fn known_segment_fallbacks() {
        use rand_xoshiro::Xoshiro256PlusPlus;
        use rand_xoshiro::rand_core::SeedableRng;

        let mut rng = Xoshiro256PlusPlus::seed_from_u64(42);
        for x in fixed::split_fallbacks(&mut rng, 4, 32) {
            let canonical = bs58::encode(x).into_vec();
            let mut expected = [b'1'; 88];
            expected[88 - canonical.len()..].copy_from_slice(&canonical);
            assert_eq!(fixed::encode_ct_64(&x), expected);
        }
    }
}
