#![cfg(feature = "constant-time")]

use faster_base58::ct;
use proptest::prelude::*;

macro_rules! cases {
    ($name:ident, $n:literal, $l:literal, $enc:ident, $dec:ident,
     $canon:ident, $padded:ident, $canonical_dec:ident) => {
        mod $name {
            use super::*;

            fn check(input: [u8; $n]) {
                let expected = bs58::encode(input).into_vec();
                let mut padded = [b'1'; $l];
                padded[$l - expected.len()..].copy_from_slice(&expected);
                assert_eq!(ct::$enc(&input), padded);
                assert_eq!(ct::$dec(&padded).unwrap(), input);
                let canonical = ct::$canon(&input);
                assert_eq!(canonical.padded(), &padded);
                assert_eq!(canonical.expose_bytes(), expected);
                assert_eq!(ct::$canonical_dec(&expected).unwrap(), input);
                assert_eq!(ct::$padded(&padded, canonical.expose_len()).unwrap(), input);
                for len in 0..=u8::MAX {
                    assert_eq!(
                        bool::from(ct::$padded(&padded, len).is_some()),
                        len == canonical.expose_len()
                    );
                }
            }

            #[test]
            fn boundaries() {
                check([0; $n]);
                check([255; $n]);
                for zero in 0..$n {
                    let mut x = [255; $n];
                    x[..zero].fill(0);
                    check(x);
                    x.fill(0);
                    x[zero] = 1;
                    check(x);
                }
                let mut overflow = [0; $n + 1];
                overflow[0] = 1;
                let text = bs58::encode(overflow).into_vec();
                let mut padded = [b'1'; $l];
                padded[$l - text.len()..].copy_from_slice(&text);
                assert!(bool::from(ct::$dec(&padded).is_none()));
                assert!(bool::from(ct::$dec(&[b'z'; $l]).is_none()));
                assert!(bool::from(ct::$canonical_dec(&[b'1'; $n - 1]).is_none()));
                assert!(bool::from(ct::$canonical_dec(&[b'1'; $n + 1]).is_none()));
            }

            #[test]
            fn invalid_bytes_every_position() {
                let alphabet = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
                for i in 0..$l {
                    for c in 0..=u8::MAX {
                        let mut input = [b'1'; $l];
                        input[i] = c;
                        if !alphabet.contains(&c) {
                            assert!(bool::from(ct::$dec(&input).is_none()));
                        }
                    }
                }
            }

            proptest! {
                #[test]
                fn random_roundtrip(input in proptest::collection::vec(any::<u8>(), $n)) {
                    check(input.try_into().unwrap());
                }

                #[test]
                fn alphabet_text(input in proptest::collection::vec(0usize..58, $l)) {
                    let alphabet = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
                    let text: [u8; $l] = core::array::from_fn(|i| alphabet[input[i]]);
                    let decoded = ct::$dec(&text);
                    let bytes = bs58::decode(text).into_vec().unwrap();
                    let significant = &bytes[bytes.iter().take_while(|&&b| b == 0).count()..];
                    prop_assert_eq!(bool::from(decoded.is_some()), significant.len() <= $n);
                    if significant.len() <= $n {
                        prop_assert_eq!(ct::$enc(&decoded.unwrap()), text);
                    }
                }

                #[test]
                fn arbitrary_text(input in proptest::collection::vec(any::<u8>(), $l)) {
                    let input: [u8; $l] = input.try_into().unwrap();
                    let expected = bs58::decode(input).into_vec().ok().and_then(|bytes| {
                        let significant = &bytes[bytes.iter().take_while(|&&b| b == 0).count()..];
                        if significant.len() > $n {
                            return None;
                        }
                        let mut out = [0; $n];
                        out[$n - significant.len()..].copy_from_slice(significant);
                        Some(out)
                    });
                    prop_assert_eq!(ct::$dec(&input).into_option(), expected);
                }
            }
        }
    };
}

cases!(
    size32,
    32,
    44,
    encode_32,
    decode_32,
    encode_32_canonical,
    decode_32_padded,
    decode_32_canonical
);
cases!(
    size64,
    64,
    88,
    encode_64,
    decode_64,
    encode_64_canonical,
    decode_64_padded,
    decode_64_canonical
);

#[cfg(feature = "__internals")]
mod trees {
    use super::*;
    use faster_base58::internals::{decode_ct_ntt, encode_ct_ntt};

    fn check_bytes(bytes: &[u8]) {
        let text = encode_ct_ntt(bytes).unwrap();
        let canonical = bs58::encode(bytes).into_vec();
        let mut expected = vec![b'1'; bytes.len().div_ceil(29) * 40];
        let offset = expected.len() - canonical.len();
        expected[offset..].copy_from_slice(&canonical);
        assert_eq!(text, expected);
        let (out, ok) = decode_ct_ntt(&text).unwrap();
        assert!(bool::from(ok));
        let (padding, actual) = out.split_at(out.len() - bytes.len());
        assert!(padding.iter().all(|&b| b == 0));
        assert_eq!(actual, bytes);
    }

    fn check_text(text: &[u8]) {
        let (out, ok) = decode_ct_ntt(text).unwrap();
        assert_eq!(out.len(), text.len().div_ceil(40) * 32);
        let decoded = bs58::decode(text).into_vec();
        assert_eq!(bool::from(ok), decoded.is_ok());
        if let Ok(bytes) = decoded {
            let significant = &bytes[bytes.iter().take_while(|&&b| b == 0).count()..];
            let (padding, actual) = out.split_at(out.len() - significant.len());
            assert!(padding.iter().all(|&b| b == 0));
            assert_eq!(actual, significant);
        }
    }

    #[test]
    fn widths_and_invalid_positions() {
        for n in [
            0, 1, 28, 29, 30, 39, 40, 41, 57, 58, 59, 79, 80, 81, 115, 116, 117, 159, 160, 161,
            511, 1025, 4097,
        ] {
            check_bytes(&vec![0; n]);
            check_bytes(&vec![255; n]);
            check_text(&vec![b'z'; n]);
            check_text(&vec![b'1'; n]);
        }
        for i in 0..161 {
            let mut text = [b'2'; 161];
            text[i] = 0xff;
            check_text(&text);
        }
    }

    proptest! {
        #[test]
        fn numeric_bytes(x in proptest::collection::vec(any::<u8>(),0..512)) {
            check_bytes(&x);
        }
        #[test]
        fn numeric_chars(x in proptest::collection::vec(0usize..58,0..512)) {
            let alphabet = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
            check_text(&x.into_iter().map(|i|alphabet[i]).collect::<Vec<_>>());
        }
    }
}
