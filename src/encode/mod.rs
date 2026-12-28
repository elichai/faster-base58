//! Base58 (Bitcoin alphabet) encoding. See DESIGN.md for the design.
//!
//! - [`encode_batched`] (`batched.rs`): quadratic, one base-58^10 limb update per seven
//!   input bytes, in place in the output.
//! - `dc.rs`: divide and conquer by powers of 58^10,
//!   each division Barrett's with a Newton reciprocal, over any `Multiplier`.
//! - [`matrix`] (`matrix.rs`): a matrix of powers with the decoder's SIMD
//!   multiply-adds, up to 8 KiB, and a fixed-size path for 32 and 64 bytes
//!   (`matrix/fixed.rs`).

pub(crate) mod batched;
#[cfg(any(feature = "alloc", test, kani))]
pub(crate) mod dc;
pub(crate) mod matrix;
#[cfg(any(all(feature = "alloc", not(feature = "cache")), test, kani))]
pub(crate) mod stack;
#[cfg(test)]
mod tests;

pub use batched::encode_batched;
#[cfg(any(test, feature = "__internals", kani))]
pub use dc::{Leaves, encode_tuned};

use crate::common::BASE;

/// `floor(log_58(2) * 2^64)`.
const LOG58_2: u128 = 3148993499475808360;

/// An upper bound on the encoded length of `len` bytes, saturating at `usize::MAX`.
#[inline(always)]
#[must_use]
pub const fn max_encoded_len(len: usize) -> usize {
    // Leading zero bytes take one character each, fewer than any other byte, so `len`
    // bytes encode to at most the digits of 2^(8 len) - 1.
    // Shift by 61 instead of multiplying by 8, so even `usize::MAX` fits in `u128`.
    let bound = ((len as u128 * (LOG58_2 + 1)) >> 61) + 1;
    if bound > usize::MAX as u128 {
        usize::MAX
    } else {
        bound as usize
    }
}

/// A lower bound on the digits of a value of `bits` significant bits, at most two below
/// the actual count: the value is at least 2^(bits - 1), and below 2^bits, whose digit
/// count is at most one more.
#[inline(always)]
pub(crate) fn min_digits(bits: u64) -> usize {
    debug_assert!(bits > 0);
    // `LOG58_2` rounds down, which loses at most one digit while `bits < 2^64`.
    (((bits - 1) as u128 * LOG58_2) >> 64) as usize + 1
}

/// Significant bits of the big-endian `x`, whose first byte is not zero.
#[inline(always)]
pub(crate) fn bits(x: &[u8]) -> u64 {
    8 * x.len() as u64 - x[0].leading_zeros() as u64
}

/// Splits off the leading zero bytes, each of which encodes to a '1'.
#[inline(always)]
pub(crate) fn split_zeros(input: &[u8]) -> (usize, &[u8]) {
    // On M5 Pro, checking the first byte separately gave no clear win on
    // dense inputs. Starting at byte zero skips an eight-zero prefix in one load.
    let mut digits = input;
    while let Some((word, rest)) = digits.split_first_chunk::<8>() {
        if *word != [0; 8] {
            break;
        }
        digits = rest;
    }
    while let [0, rest @ ..] = digits {
        digits = rest;
    }
    (input.len() - digits.len(), digits)
}

/// The ten characters of a limb below [`BASE`], most significant first.
#[cfg(target_family = "wasm")]
fn ten_digits(y: u64) -> [u8; 10] {
    debug_assert!(y < BASE);
    // The fixed-point formatter calls __multi3 on Wasm. Split at six
    // digits so each outer four-digit group fits in u32 (58^4 < 2^24).
    const PAIR: u64 = 58 * 58;
    let high = (y / PAIR.pow(3)) as u32;
    let low = y % PAIR.pow(3);
    let bottom = (low % PAIR.pow(2)) as u32;
    let p = PAIR as u32;
    let parts = [
        high / p,
        high % p,
        (low / PAIR.pow(2)) as u32,
        bottom / p,
        bottom % p,
    ];
    let mut digits = [0; 10];
    for (dst, index) in digits.as_chunks_mut::<2>().0.iter_mut().zip(parts) {
        *dst = matrix::CHAR_PAIRS[index as usize];
    }
    digits
}

#[cfg(not(target_family = "wasm"))]
fn ten_digits(y: u64) -> [u8; 10] {
    debug_assert!(y < BASE);
    const PAIR: u64 = 58 * 58;
    const RECIP: u128 = (1u128 << 110).div_ceil(PAIR.pow(4) as u128);
    const _: () = assert!(RECIP < 1 << 64 && PAIR.pow(4) < 1 << 47 && BASE < 1 << 59);

    // Start just above y / PAIR^4 in fixed point with 48 fractional bits.
    // Rounding RECIP up and adding one after truncation overshoots by at
    // most 1 + y/2^62 < 2 units. Even after four multiplies by PAIR this
    // adds less than 1 to y, so all five integer parts are exact.
    let mut value = ((y as u128 * RECIP) >> 62) as u64 + 1;
    let mut digits = [0; 10];
    for pair in digits.as_chunks_mut::<2>().0 {
        *pair = matrix::CHAR_PAIRS[(value >> 48) as usize];
        value = (value & ((1 << 48) - 1)) * PAIR;
    }
    digits
}

#[cfg(kani)]
mod verification {
    use super::max_encoded_len;

    #[kani::proof]
    fn encoded_capacity_never_panics() {
        let len: usize = kani::any();
        let _ = max_encoded_len(len);
    }

    #[kani::proof]
    fn encoded_capacity_covers_input() {
        let len: usize = kani::any();
        assert!(max_encoded_len(len) >= len);
    }

    #[kani::proof]
    fn encoded_capacity_endpoint_saturates() {
        assert_eq!(max_encoded_len(usize::MAX), usize::MAX);
    }

    // A mathematical lemma, proved for every usize before it is used as a
    // verified stub. It does not replace max_encoded_len or its multiplication.
    #[kani::ensures(|_: &()|
        (len as u128 + 1) * (super::LOG58_2 + 1)
            == len as u128 * (super::LOG58_2 + 1) + (super::LOG58_2 + 1))]
    #[kani::ensures(|_: &()| len == usize::MAX
        || (len + 1) as u128 * (super::LOG58_2 + 1)
            == len as u128 * (super::LOG58_2 + 1) + (super::LOG58_2 + 1))]
    fn capacity_affine_step(len: usize) {
        let _ = len;
    }

    #[kani::proof_for_contract(capacity_affine_step)]
    fn capacity_affine_step_lemma() {
        capacity_affine_step(kani::any());
    }

    fn capacity_clamp(product: u128) -> usize {
        let bound = (product >> 61) + 1;
        if bound > usize::MAX as u128 {
            usize::MAX
        } else {
            bound as usize
        }
    }

    #[kani::requires(product <= u128::MAX - (super::LOG58_2 + 1))]
    #[kani::ensures(|_: &()|
        capacity_clamp(product + (super::LOG58_2 + 1)) >= capacity_clamp(product))]
    fn capacity_shift_clamp_step(product: u128) {
        let _ = product;
    }

    #[kani::proof_for_contract(capacity_shift_clamp_step)]
    fn capacity_shift_clamp_step_lemma() {
        capacity_shift_clamp_step(kani::any());
    }

    #[kani::requires(product == len as u128 * (super::LOG58_2 + 1))]
    #[kani::ensures(|result: &usize| *result == capacity_clamp(product))]
    fn capacity_at_product(len: usize, product: u128) -> usize {
        let _ = product;
        max_encoded_len(len)
    }

    #[kani::proof_for_contract(capacity_at_product)]
    fn capacity_at_product_lemma() {
        let _ = capacity_at_product(kani::any(), kani::any());
    }

    #[kani::proof]
    #[kani::stub_verified(capacity_affine_step)]
    #[kani::stub_verified(capacity_shift_clamp_step)]
    #[kani::stub_verified(capacity_at_product)]
    fn encoded_capacity_adjacent_monotonicity_at_products() {
        let len: usize = kani::any();
        kani::assume(len < usize::MAX);
        let product = len as u128 * (super::LOG58_2 + 1);
        capacity_affine_step(len);
        capacity_shift_clamp_step(product);
        let here = capacity_at_product(len, product);
        let next = capacity_at_product(len + 1, product + (super::LOG58_2 + 1));
        assert!(next >= here);
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn one_byte_borrowed_api_preserves_exact_array_contracts() {
        let byte: u8 = kani::any();
        let capacity: usize = kani::any();
        kani::assume(capacity <= 3);
        let mut output = [0xA5; 5];
        let result = crate::Base58::bitcoin()
            .encode([byte])
            .onto(&mut output[1..1 + capacity]);
        let digits = if byte < 58 { 1 } else { 2 };
        if capacity < digits {
            assert!(matches!(result, Err(crate::BufferTooSmall)));
        } else {
            let text = result.unwrap();
            assert_eq!(text.len(), digits);
            assert_eq!(
                text.as_bytes()[digits - 1],
                crate::common::ALPHABET[(byte % 58) as usize]
            );
            if digits == 2 {
                assert_eq!(
                    text.as_bytes()[0],
                    crate::common::ALPHABET[(byte / 58) as usize]
                );
            }
            assert_eq!(
                crate::Base58::bitcoin()
                    .decode(text)
                    .into_array::<1>()
                    .unwrap()[0],
                byte
            );
            assert!(matches!(
                crate::Base58::bitcoin().decode(text).into_array::<0>(),
                Err(crate::Error::BufferTooSmall)
            ));
            assert!(matches!(
                crate::Base58::bitcoin().decode(text).into_array::<2>(),
                Err(crate::Error::InvalidLength {
                    expected: 2,
                    actual: 1
                })
            ));
        }
        assert_eq!(output[0], 0xA5);
        assert!(output[1 + capacity..].iter().all(|&c| c == 0xA5));
        if capacity >= digits {
            assert!(output[1 + digits..].iter().all(|&c| c == 0xA5));
        }
    }
}
