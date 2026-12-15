#![cfg(feature = "constant-time")]

use faster_base58::{Base58, ct};
use proptest::prelude::*;

fn ct() -> ct::ConstantTime {
    Base58::bitcoin().constant_time().unwrap()
}

macro_rules! cases {
    ($name:ident, $n:literal, $l:literal) => {
        mod $name {
            use super::*;

            fn check(input: [u8; $n]) {
                let expected = bs58::encode(input).into_vec();
                let mut padded = [b'1'; $l];
                padded[$l - expected.len()..].copy_from_slice(&expected);
                assert_eq!(ct().encode(&input).padded(), padded);
                assert_eq!(ct().decode::<$n>(&padded).padded().unwrap(), input);
                let canonical = ct().encode(&input).canonical();
                assert_eq!(canonical.padded(), &padded);
                assert_eq!(canonical.expose_bytes(), expected);
                assert_eq!(ct().decode::<$n>(&expected).canonical().unwrap(), input);
                assert_eq!(
                    ct().decode::<$n>(&padded)
                        .padded_canonical(canonical.expose_len())
                        .unwrap(),
                    input
                );
                for len in 0..=u8::MAX {
                    assert_eq!(
                        bool::from(ct().decode::<$n>(&padded).padded_canonical(len).is_some()),
                        len == canonical.expose_len()
                    );
                }
            }

            #[test]
            fn boundaries() {
                for len in [0, $l - 1, $l + 1] {
                    let text = &[b'1'; $l + 1][..len];
                    assert!(bool::from(ct().decode::<$n>(text).padded().is_none()));
                    assert!(bool::from(
                        ct().decode::<$n>(text).padded_canonical($n).is_none()
                    ));
                }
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
                assert!(bool::from(ct().decode::<$n>(&padded).padded().is_none()));
                assert!(bool::from(
                    ct().decode::<$n>(&[b'z'; $l]).padded().is_none()
                ));
                assert!(bool::from(
                    ct().decode::<$n>(&[b'1'; $n - 1]).canonical().is_none()
                ));
                assert!(bool::from(
                    ct().decode::<$n>(&[b'1'; $n + 1]).canonical().is_none()
                ));
            }

            #[test]
            fn invalid_bytes_every_position() {
                let alphabet = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
                for i in 0..$l {
                    for c in 0..=u8::MAX {
                        let mut input = [b'1'; $l];
                        input[i] = c;
                        if !alphabet.contains(&c) {
                            assert!(bool::from(ct().decode::<$n>(&input).padded().is_none()));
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
                    let decoded = ct().decode::<$n>(&text).padded();
                    let bytes = bs58::decode(text).into_vec().unwrap();
                    let significant = &bytes[bytes.iter().take_while(|&&b| b == 0).count()..];
                    prop_assert_eq!(bool::from(decoded.is_some()), significant.len() <= $n);
                    if significant.len() <= $n {
                        prop_assert_eq!(ct().encode(&decoded.unwrap()).padded(), text);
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
                    prop_assert_eq!(ct().decode::<$n>(&input).padded().into_option(), expected);
                }
            }
        }
    };
}

cases!(size32, 32, 44);
cases!(size64, 64, 88);

#[cfg(feature = "check")]
#[test]
fn rejects_checked_configurations() {
    let base = Base58::bitcoin();
    for config in [
        base.with_check(),
        base.with_check_version(0),
        base.with_check_version(255),
    ] {
        assert_eq!(config.constant_time().unwrap_err(), ct::UnsupportedCheck);
    }
}
