//! Experimental fixed-size, fixed-work Base58 conversions.
//!
//! This API uses the Bitcoin alphabet but **numeric**, left-padded Base58:
//! 32 bytes always encode to 44 characters, and 64 bytes to 88. An ordinary
//! Bitcoin Base58 decoder interprets extra leading '1' characters as extra
//! zero bytes. Use the canonical wrappers for interoperability.
//!
//! All conversion loops, addresses and output sizes are intended to depend
//! only on public dimensions and CPU capabilities. Invalid bytes and overflow
//! are accumulated into a [`Choice`], not early errors. No allocation is
//! required. The caller must not branch on validity or use secret lengths as
//! offsets unless intentionally declassifying them.
//!
//! # Security status
//!
//! This is an experimental constant-time candidate, not a verified guarantee.
//! Compiler output, instruction latency, and microarchitectural behavior must
//! be audited per target/toolchain, especially Wasm and 32-bit targets. This
//! API does not zeroize temporaries or protect against power/EM leakage.
//! See the repository's constant-time verification notes.

pub use ctutils::{Choice, CtOption};

use crate::common::{BASE, CHUNK};
use crate::encode::matrix::fixed;

/// Encode 32 big-endian bytes as exactly 44 numeric Base58 characters.
#[must_use]
pub fn encode_32(input: &[u8; 32]) -> [u8; 44] {
    fixed::encode_ct_32(input)
}

/// Encode 64 big-endian bytes as exactly 88 numeric Base58 characters.
#[must_use]
pub fn encode_64(input: &[u8; 64]) -> [u8; 88] {
    fixed::encode_ct_64(input)
}

/// Decode exactly 44 numeric Base58 characters. Invalid bytes or a value
/// >= 2^256 give a false validity flag, after processing all input bytes.
#[must_use]
pub fn decode_32(input: &[u8; 44]) -> CtOption<[u8; 32]> {
    let (bytes, valid) = decode::<32, 4>(input);
    CtOption::new(bytes, valid)
}

/// Decode exactly 88 numeric Base58 characters. Invalid bytes or a value
/// >= 2^512 give a false validity flag, after processing all input bytes.
#[must_use]
pub fn decode_64(input: &[u8; 88]) -> CtOption<[u8; 64]> {
    let (bytes, valid) = decode::<64, 8>(input);
    CtOption::new(bytes, valid)
}

#[cfg(any(
    feature = "__internals",
    test,
    not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))
))]
#[inline(always)]
pub(crate) fn digit_to_ascii(d: u8) -> u8 {
    let ge = |n| Choice::from_u8_le(n, d).to_u8();
    b'1'.wrapping_add(d)
        .wrapping_add(7 * ge(9))
        .wrapping_add(ge(17))
        .wrapping_add(ge(22))
        .wrapping_add(6 * ge(33))
        .wrapping_add(ge(44))
}

#[cfg(any(
    feature = "__internals",
    test,
    not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))
))]
#[inline(always)]
pub(crate) fn four_digits(c: u32) -> [u8; 4] {
    let (hi, lo) = (c / 3364, c % 3364);
    [
        digit_to_ascii((hi / 58) as u8),
        digit_to_ascii((hi % 58) as u8),
        digit_to_ascii((lo / 58) as u8),
        digit_to_ascii((lo % 58) as u8),
    ]
}

#[inline(always)]
fn ascii_to_digit(c: u8) -> (u8, Choice) {
    let mut digit = 0;
    let mut valid = Choice::FALSE;
    for (start, len, base) in [
        (b'1', 9, 0),
        (b'A', 8, 9),
        (b'J', 5, 17),
        (b'P', 11, 22),
        (b'a', 11, 33),
        (b'm', 14, 44),
    ] {
        let offset = c.wrapping_sub(start);
        let hit = Choice::from_u8_lt(offset, len);
        digit |= offset.wrapping_add(base) & hit.to_u8_mask();
        valid |= hit;
    }
    (digit, valid)
}

#[inline(always)]
fn parse(input: &[u8], valid: &mut Choice) -> u64 {
    let mut value = 0u64;
    for &c in input {
        let (digit, ok) = ascii_to_digit(c);
        *valid &= ok;
        value = value.wrapping_mul(58).wrapping_add(u64::from(digit));
    }
    value
}

/// Fixed-limb Horner evaluation in base 58^10. The head length and number
/// of limbs are public. Invalid characters map to zero, so every chunk is
/// < BASE and every multiply-add fits in u128. The OR of the discarded
/// high words is nonzero iff some prefix exceeds the output capacity.
#[inline(always)]
pub(crate) fn decode<const N: usize, const W: usize>(input: &[u8]) -> ([u8; N], Choice) {
    const { assert!(N == 8 * W && W > 0) };
    let (head, tail) = input.as_rchunks::<CHUNK>();
    let mut valid = Choice::TRUE;
    let mut limbs = [0u64; W];
    limbs[0] = parse(head, &mut valid);
    let mut overflow = 0u64;
    for chunk in tail {
        let mut carry = parse(chunk, &mut valid);
        for limb in &mut limbs {
            let v = u128::from(*limb)
                .wrapping_mul(u128::from(BASE))
                .wrapping_add(u128::from(carry));
            *limb = v as u64;
            carry = (v >> 64) as u64;
        }
        overflow |= carry;
    }
    let mut bytes = [0; N];
    for (out, limb) in bytes
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(limbs.into_iter().rev())
    {
        *out = limb.to_be_bytes();
    }
    (bytes, valid & !Choice::from_u64_nz(overflow))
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

/// Compute canonical Bitcoin Base58 in fixed-size, right-aligned storage.
#[must_use]
pub fn encode_32_canonical(input: &[u8; 32]) -> Canonical<44> {
    let padded = encode_32(input);
    Canonical {
        len: canonical_len(input, &padded),
        padded,
    }
}

/// Compute canonical Bitcoin Base58 in fixed-size, right-aligned storage.
#[must_use]
pub fn encode_64_canonical(input: &[u8; 64]) -> Canonical<88> {
    let padded = encode_64(input);
    Canonical {
        len: canonical_len(input, &padded),
        padded,
    }
}

/// Validate a 44-character numeric encoding and its claimed canonical length.
/// The length is used only in a constant-time equality test.
#[must_use]
pub fn decode_32_padded(input: &[u8; 44], len: u8) -> CtOption<[u8; 32]> {
    let (bytes, valid) = decode::<32, 4>(input);
    CtOption::new(
        bytes,
        valid & Choice::from_u8_eq(len, canonical_len(&bytes, input)),
    )
}

/// Validate an 88-character numeric encoding and its claimed canonical length.
#[must_use]
pub fn decode_64_padded(input: &[u8; 88], len: u8) -> CtOption<[u8; 64]> {
    let (bytes, valid) = decode::<64, 8>(input);
    CtOption::new(
        bytes,
        valid & Choice::from_u8_eq(len, canonical_len(&bytes, input)),
    )
}

/// Decode ordinary canonical Bitcoin Base58 into 32 bytes.
/// The input length is public; the contents are processed with fixed work
/// for that length. Rejects noncanonical encodings and wrong decoded sizes.
#[must_use]
pub fn decode_32_canonical(input: &[u8]) -> CtOption<[u8; 32]> {
    if !(32..=44).contains(&input.len()) {
        return CtOption::new([0; 32], Choice::FALSE);
    }
    let mut padded = [b'1'; 44];
    padded[44 - input.len()..].copy_from_slice(input);
    decode_32_padded(&padded, input.len() as u8)
}

/// Decode ordinary canonical Bitcoin Base58 into 64 bytes.
/// As with [`decode_32_canonical`], the input length is public.
#[must_use]
pub fn decode_64_canonical(input: &[u8]) -> CtOption<[u8; 64]> {
    if !(64..=88).contains(&input.len()) {
        return CtOption::new([0; 64], Choice::FALSE);
    }
    let mut padded = [b'1'; 88];
    padded[88 - input.len()..].copy_from_slice(input);
    decode_64_padded(&padded, input.len() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{ALPHABET, DIGITS};

    #[test]
    fn alphabet_exhaustive() {
        for (i, &c) in ALPHABET.iter().enumerate() {
            assert_eq!(digit_to_ascii(i as u8), c);
        }
        for c in 0..=u8::MAX {
            let (d, valid) = ascii_to_digit(c);
            assert_eq!(bool::from(valid), DIGITS[c as usize] != 0xFF);
            if bool::from(valid) {
                assert_eq!(d, DIGITS[c as usize]);
            } else {
                assert_eq!(d, 0);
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
            assert_eq!(encode_64(&x), expected);
        }
    }
}
