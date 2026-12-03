mod support;

use faster_base58::internals::{self, Leaves};
use proptest::prelude::*;
use support::{ALPHABET, check_decode, check_encode, check_round_trip};

type TunedEncode =
    fn(&[u8], &mut [u8], usize, usize, Leaves) -> Result<usize, faster_base58::BufferTooSmall>;
const TUNED_ENCODERS: &[(&str, TunedEncode)] = &[
    ("dc-tuned", internals::encode_karatsuba_with),
    ("ntt-tuned", internals::encode_ntt_with),
    ("malachite-tuned", support::malachite::encode_malachite_with),
];

fn lengths() -> impl Strategy<Value = usize> {
    prop_oneof![
        8 => 0usize..513,
        2 => prop::sample::select(vec![
            0, 1, 6, 7, 8, 9, 10, 11, 21, 22, 23, 31, 32, 33, 63, 64, 65,
            511, 512, 513, 767, 768, 769, 1279, 1280, 1281, 1503, 1504, 1505,
            3071, 3072, 3073, 3583, 3584, 3585, 4095, 4096, 4097, 5119, 5120,
            5121, 5631, 5632, 5633, 8191, 8192, 8193,
        ]),
        1 => 0usize..8194,
    ]
}

fn bytes() -> impl Strategy<Value = Vec<u8>> {
    lengths().prop_flat_map(|len| prop::collection::vec(any::<u8>(), len))
}

/// Inserts, removes or replaces one element; an empty vector gets `value` appended.
fn edit(v: &mut Vec<u8>, kind: u8, position: usize, value: u8) {
    if v.is_empty() || kind == 0 {
        v.insert(position % (v.len() + 1), value);
    } else if kind == 1 {
        v.remove(position % v.len());
    } else {
        let at = position % v.len();
        v[at] = value;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::default())]

    #[test]
    fn every_encoder_matches_independent_oracle(mut data in bytes(), zeros in 0usize..40, capacity in any::<usize>()) {
        let leading = zeros.min(data.len());
        data[..leading].fill(0);
        check_round_trip(&data, capacity);
    }

    /// The oracles switch from bs58 to malachite-nz above `BS58_MAX_LEN`; these lengths
    /// reach 8,193 bytes on both sides of it.
    #[test]
    fn malachite_reference_matches_bs58(mut data in bytes(), zeros in 0usize..40, position in any::<usize>(), byte in any::<u8>()) {
        let leading = zeros.min(data.len());
        data[..leading].fill(0);
        let mut text = bs58::encode(&data).into_vec();
        prop_assert_eq!(&support::reference::encode(&data), &text);
        prop_assert_eq!(support::reference::decode(&text), Ok(data));
        // The inserted byte may be a digit, invalid ASCII or part of non-ASCII input.
        text.insert(position % (text.len() + 1), byte);
        prop_assert_eq!(support::reference::decode(&text), support::bs58_decode(&text));
    }

    /// The residue oracle accepts the bs58 encoding and rejects any other digit string or
    /// bytes, including changed zero prefixes. One-digit replacements are always rejected.
    #[test]
    fn residue_oracle_accepts_only_the_encoding(mut data in bytes(), zeros in 0usize..40, kind in 0u8..3, position in any::<usize>(), byte in any::<u8>()) {
        let leading = zeros.min(data.len());
        data[..leading].fill(0);
        let text = bs58::encode(&data).into_vec();
        prop_assert!(support::residue::matches(&data, &text));
        let mut other = text.clone();
        edit(&mut other, kind, position, ALPHABET[byte as usize % 58]);
        prop_assert_eq!(support::residue::matches(&data, &other), other == text);
        let mut changed = data.clone();
        edit(&mut changed, kind, position, byte);
        prop_assert_eq!(support::residue::matches(&changed, &text), changed == data);
    }

    #[test]
    fn arbitrary_base58_decodes(digits in lengths().prop_flat_map(|n| prop::collection::vec(0u8..58, n)), capacity in any::<usize>()) {
        let input: String = digits.iter().map(|&d| ALPHABET[d as usize] as char).collect();
        check_decode(&input, capacity);
    }

    #[test]
    fn malformed_utf8_strings_report_first_bad_byte(data in prop::collection::vec(any::<u8>(), 0..2049), capacity in any::<usize>()) {
        // The public backends accept &str. Invalid UTF-8 is outside that API's domain.
        check_decode(&data, capacity);
    }

    #[test]
    fn injected_invalid_bytes_report_first_index(digits in prop::collection::vec(0u8..58, 0..8194), position in any::<usize>(), invalid in any::<u8>()) {
        let mut input: String = digits.iter().map(|&d| ALPHABET[d as usize] as char).collect();
        let at = position % (input.len() + 1);
        let bad = if ALPHABET.contains(&invalid) { '\0' } else { char::from(invalid) };
        input.insert(at, bad);
        assert_eq!(support::oracle_decode(&input), Err(at));
        check_decode(&input, position);
    }
}

#[test]
fn recursive_and_ntt_boundaries_match_reference() {
    // 64 KiB crosses the x86 IFMA NTT thresholds too. Adjacent sizes exercise partial limbs.
    for len in [
        16_383usize,
        16_384,
        16_385,
        32_767,
        32_768,
        32_769,
        65_535,
        65_536,
        65_537,
    ] {
        let mut data: Vec<u8> = (0..len)
            .map(|i| (i.wrapping_mul(73) ^ (i >> 7)) as u8)
            .collect();
        data[0] = 0xFF;
        data[len / 3..len / 2].fill(0);
        data[2 * len / 3..].fill(0xFF);
        check_round_trip(&data, len / 2);
    }
}

#[test]
fn large_ntt_decode_matches_independent_reference() {
    // This exceeds the retained log18 tables and exercises the owned-table budget.
    let len = (1 << 20) + 1;
    let data: Vec<u8> = (0..len).map(|i| (i * 73 + 1) as u8).collect();
    let text = support::reference::encode(&data);
    for decode in [internals::decode_ntt, internals::decode_ntt_cached] {
        let mut output = vec![0xa5; len + 1];
        assert_eq!(decode(&text, &mut output[..len]), Ok(len));
        assert_eq!(&output[..len], &data);
        assert_eq!(output[len], 0xa5);
    }
}

#[test]
fn radix_hooks_fall_back_above_the_transform_limit() {
    let input = vec![1; (1 << 24) + 1];
    for encode in [
        internals::encode_radix as support::Encode,
        internals::encode_radix_portable,
    ] {
        assert_eq!(encode(&input, &mut []), Err(faster_base58::BufferTooSmall));
    }
}

#[test]
fn leading_zeros_and_carry_boundaries() {
    for len in [0, 1, 7, 8, 10, 32, 64, 512, 768, 1504, 5121, 8193] {
        for data in [vec![0; len], vec![0xFF; len]] {
            check_round_trip(&data, len);
        }
    }
    for exponent in [1, 9, 10, 11, 19, 20, 21, 5119, 5120, 5121, 8193] {
        for text in ["z".repeat(exponent), format!("2{}", "1".repeat(exponent))] {
            let data = bs58::decode(&text).into_vec().unwrap();
            check_encode(&data, exponent);
            check_decode(&text, exponent);
        }
    }
}

#[test]
fn tuned_backends_match_bs58() {
    for len in [0, 1, 33, 513, 8193] {
        let data: Vec<u8> = (0..len).map(|i| (i * 73 + 1) as u8).collect();
        let want = bs58::encode(&data).into_vec();
        for leaves in [Leaves::Horner, Leaves::Matrix] {
            let max = if leaves == Leaves::Horner { 256 } else { 1024 };
            for leaf in [1, 32, max] {
                for &(name, encode) in TUNED_ENCODERS {
                    for threshold in [0, usize::MAX] {
                        let mut out = vec![0xA5; want.len() + 17];
                        assert_eq!(
                            encode(&data, &mut out, threshold, leaf, leaves),
                            Ok(want.len()),
                            "{name}: {len} bytes, {leaves:?} leaf {leaf}, threshold {threshold}"
                        );
                        assert_eq!(&out[..want.len()], &want);
                        assert!(out[want.len()..].iter().all(|&x| x == 0xA5));
                    }
                }
            }
        }
        // min=0 sends even empty/all-zero input directly to the matrix conversion.
        if support::significant_bytes(&data) <= internals::MATRIX_ENCODE_MAX_BYTES {
            for min in [0, 1, usize::MAX] {
                let mut out = vec![0; want.len()];
                assert_eq!(
                    internals::encode_matrix_with(&data, &mut out, min),
                    Ok(want.len())
                );
                assert_eq!(out, want);
            }
        }
        for cached in [false, true] {
            for threshold in [0, 1, usize::MAX] {
                for prepared in [0, 1, usize::MAX] {
                    let mut out = vec![0; data.len()];
                    assert_eq!(
                        internals::decode_ntt_with(&want, &mut out, cached, threshold, prepared),
                        Ok(data.len())
                    );
                    assert_eq!(out, data);
                }
            }
        }
    }
}

#[test]
fn tuning_preconditions_reject_invalid_values() {
    for &(_, encode) in TUNED_ENCODERS {
        for (leaves, leaf) in [
            (Leaves::Horner, 0),
            (Leaves::Horner, 257),
            (Leaves::Matrix, 0),
            (Leaves::Matrix, 1025),
        ] {
            std::panic::catch_unwind(|| encode(&[], &mut [], 0, leaf, leaves)).unwrap_err();
        }
    }
    std::panic::catch_unwind(|| {
        let data = vec![1; internals::MATRIX_ENCODE_MAX_BYTES + 1];
        let mut out = vec![0; faster_base58::Base58::bitcoin().max_encoded_len(data.len())];
        let _ = internals::encode_matrix_with(&data, &mut out, 0);
    })
    .unwrap_err();
}

#[test]
fn ntt_mul_and_wrapped_hooks_match_mul_with() {
    let cases: [(&[u64], &[u64]); 3] = [
        (&[], &[1, 2, 3, 4]),
        (&[u64::MAX; 4], &[u64::MAX; 4]),
        (&[0x1234_5678_9abc_def0; 20], &[0xfedc_ba98_7654_3210; 20]),
    ];
    for (a, b) in cases {
        let mut want = vec![0u64; a.len() + b.len()];
        let mut scratch = vec![0u64; internals::scratch_len(a.len().max(b.len()))];
        internals::mul_with(&mut want, a, b, &mut scratch, internals::ifma_threshold());
        for cached in [false, true] {
            for portable in [false, true] {
                for prepare in [false, true] {
                    for max_log in [None, Some(5)] {
                        let mut got = vec![0xA5A5_A5A5_A5A5_A5A5u64; want.len()];
                        internals::ntt_mul(&mut got, a, b, cached, portable, prepare, max_log);
                        assert_eq!(got, want);
                    }
                    for wrap_len in [4usize, 16] {
                        let mut want_w = vec![0u64; wrap_len];
                        internals::fold_wrapped(&mut want_w, &want);
                        if want_w.iter().all(|&x| x == u64::MAX) {
                            want_w.fill(0);
                        }
                        let mut got_w = vec![0xA5A5_A5A5_A5A5_A5A5u64; wrap_len];
                        internals::ntt_mul_wrapped(&mut got_w, a, b, cached, portable, prepare);
                        if got_w.iter().all(|&x| x == u64::MAX) {
                            got_w.fill(0);
                        }
                        assert_eq!(got_w, want_w);
                    }
                }
            }
        }
    }
}
