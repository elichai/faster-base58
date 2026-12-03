#![cfg(feature = "alloc")]

//! Owned encoding and decoding must keep their tighter allocations large enough for every value.

#[path = "support/scalar.rs"]
mod scalar;

use faster_base58::{Base58, Error};
use proptest::prelude::*;

fn check_decode(input: &str, expected: &[u8]) {
    let output = Base58::bitcoin().decode(input).into_vec().unwrap();
    assert_eq!(output, expected);
    assert!(output.capacity() <= input.len());
    let zeros = input.bytes().take_while(|&byte| byte == b'1').count();
    let digits = input.len() - zeros;
    let bound = zeros + ((digits as u128 * 47).div_ceil(64) as usize) + usize::from(digits != 0);
    assert!(output.capacity() <= bound);
}

fn encoded_capacity_bound(input: &[u8]) -> usize {
    let zeros = input.iter().take_while(|&&byte| byte == 0).count();
    let rest = input.len() - zeros;
    if rest == 0 {
        zeros
    } else {
        zeros + Base58::bitcoin().max_encoded_len(rest)
    }
}

fn check_encode(input: &[u8], expected: &[u8]) {
    let bound = encoded_capacity_bound(input);
    let vec_out = Base58::bitcoin().encode(input).into_vec();
    assert_eq!(vec_out, expected);
    assert!(
        vec_out.capacity() <= bound,
        "len={}, cap={}, bound={bound}",
        input.len(),
        vec_out.capacity()
    );

    let str_out = Base58::bitcoin().encode(input).into_string();
    assert_eq!(str_out.as_bytes(), expected);
    assert!(
        str_out.capacity() <= bound,
        "len={}, cap={}, bound={bound}",
        input.len(),
        str_out.capacity()
    );
}

#[test]
fn maximum_digit_values_fit_at_dispatch_and_rounding_boundaries() {
    for digits in [
        0, 1, 2, 3, 4, 9, 10, 11, 21, 22, 43, 44, 63, 64, 65, 87, 88, 127, 128, 129, 575, 576, 577,
        999, 1000, 1001, 1023, 1024, 1025, 5119, 5120, 5121, 5631, 5632, 5633, 8191, 8192, 8193,
        16384,
    ] {
        for zeros in [0, 1, 6000] {
            let input = "1".repeat(zeros) + &"z".repeat(digits);
            let expected = bs58::decode(&input).into_vec().unwrap();
            check_decode(&input, &expected);
        }
    }
}

#[test]
fn owned_encode_trims_leading_zeros_and_fits_boundaries() {
    for len in [
        0, 1, 2, 21, 22, 31, 32, 33, 52, 63, 64, 65, 448, 1000, 16384,
    ] {
        let all_zeros = vec![0u8; len];
        let expected = vec![b'1'; len];
        check_encode(&all_zeros, &expected);

        if len > 0 {
            for rest in [1, 2, 7, 21, 22, 31, 32, 52, 64, 448, 1000] {
                if rest > len {
                    continue;
                }
                let zeros = len - rest;
                let mut max_suffix = vec![0u8; len];
                max_suffix[zeros..].fill(0xFF);
                let expected = bs58::encode(&max_suffix).into_vec();
                check_encode(&max_suffix, &expected);

                let mut min_suffix = vec![0u8; len];
                min_suffix[zeros] = 1;
                let expected = bs58::encode(&min_suffix).into_vec();
                check_encode(&min_suffix, &expected);
            }
        }
    }
}

#[test]
fn owned_encode_fixed_sizes_every_zero_prefix() {
    for len in [32usize, 64] {
        for zeros in 0..=len {
            for fill in [0x01u8, 0x80, 0xFF] {
                let mut input = vec![0u8; len];
                input[zeros..].fill(fill);
                let expected = bs58::encode(&input).into_vec();
                check_encode(&input, &expected);
            }
        }
    }
}

#[test]
fn late_invalid_bytes_are_reported_after_long_zero_and_numeric_prefixes() {
    for significant in [0, 1, 2, 575, 576, 1024, 5632, 5633, 8193] {
        for zeros in [0, 1, 6000] {
            let prefix = "1".repeat(zeros) + &"z".repeat(significant);
            for invalid in ['\0', '0', 'O', 'I', 'l', 'é', '中', '🦀'] {
                let mut input = prefix.clone();
                input.push(invalid);
                input.push('🦀');
                assert_eq!(
                    faster_base58::Base58::bitcoin().decode(&input).into_vec(),
                    Err(Error::InvalidCharacter {
                        index: prefix.len()
                    }),
                    "significant={significant}, zeros={zeros}, invalid={invalid:?}"
                );
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::default())]

    #[test]
    fn arbitrary_radix_digits_and_zero_prefixes_fit(
        digits in prop::collection::vec(0u8..58, 0..2049),
        zeros in 0usize..2049,
    ) {
        let input: String = std::iter::repeat_n('1', zeros)
            .chain(digits.into_iter().map(|digit| scalar::ALPHABET[digit as usize] as char))
            .collect();
        let expected = bs58::decode(&input).into_vec().unwrap();
        if let Some(scalar) = scalar::decode(input.as_bytes()) {
            prop_assert_eq!(&expected, &scalar.unwrap());
        }
        check_decode(&input, &expected);
    }

    #[test]
    fn independent_scalar_values_with_long_zero_prefixes_fit(
        suffix in prop::collection::vec(any::<u8>(), 0..17),
        zeros in prop::sample::select(vec![0usize, 1, 575, 576, 1024, 5632, 5633, 8193]),
    ) {
        let mut expected = vec![0; zeros];
        expected.extend_from_slice(&suffix);
        let input = scalar::encode(&expected).unwrap();
        let input = core::str::from_utf8(&input).unwrap();
        check_decode(input, &expected);
    }

    #[test]
    fn arbitrary_bytes_with_zero_prefixes_encode_tightly(
        zeros in 0usize..2049,
        suffix in prop::collection::vec(any::<u8>(), 0..2049),
    ) {
        let mut input = vec![0u8; zeros];
        input.extend_from_slice(&suffix);
        let expected = bs58::encode(&input).into_vec();
        if let Some(scalar) = scalar::encode(&input) {
            prop_assert_eq!(&expected, &scalar);
        }
        check_encode(&input, &expected);
    }
}
