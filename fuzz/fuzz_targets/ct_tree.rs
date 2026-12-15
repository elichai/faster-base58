#![no_main]

use faster_base58::internals::{decode_ct_ntt, encode_ct_ntt};
use libfuzzer_sys::fuzz_target;
#[path = "../isa.rs"]
mod isa;

fn check(text: &[u8]) {
    let (out, valid) = decode_ct_ntt(text).unwrap();
    assert_eq!(out.len(), text.len().div_ceil(40) * 32);
    let decoded = bs58::decode(text).into_vec();
    assert_eq!(bool::from(valid), decoded.is_ok());
    if let Ok(bytes) = decoded {
        // Numeric decoding ignores the leading '1' padding.
        let value = &bytes[bytes.iter().take_while(|&&b| b == 0).count()..];
        let (zeros, actual) = out.split_at(out.len() - value.len());
        assert!(zeros.iter().all(|&b| b == 0));
        assert_eq!(actual, value);
    }
}

fuzz_target!(init: isa::init(), |data: &[u8]| {
    // Bound both allocation and the quadratic reference conversion.
    if data.len() > 1024 { return; }
    let text = encode_ct_ntt(data).unwrap();
    let canonical = bs58::encode(data).into_vec();
    let mut expected = vec![b'1'; data.len().div_ceil(29) * 40];
    let start = expected.len() - canonical.len();
    expected[start..].copy_from_slice(&canonical);
    assert_eq!(text, expected);
    check(&text);
    check(data);
});
