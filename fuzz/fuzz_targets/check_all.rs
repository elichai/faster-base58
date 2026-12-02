#![no_main]

#[path = "../../tests/support/mod.rs"]
mod support;

use faster_base58::{Base58, BufferTooSmall, Error};
use libfuzzer_sys::fuzz_target;
#[path = "../isa.rs"]
mod isa;

const CANARY: u8 = 0xA5;

// bs58's quadratic oracle bounds useful input sizes.
const MAX_INPUT_BYTES: usize = 8193;

fuzz_target!(init: isa::init(), |raw: &[u8]| {
    if raw.len() > MAX_INPUT_BYTES {
        return;
    }
    let selector = support::scalar::selector(raw);
    let version = (selector & 1 == 1).then_some((selector >> 1) as u8);
    // Keep capacity/sampling bits disjoint from bits 0..9 used by `version`.
    let cap_selector = selector >> 9;
    let codec = match version {
        Some(v) => Base58::bitcoin().with_check_version(v),
        None => Base58::bitcoin().with_check(),
    };

    // `raw` as the payload.
    let text = match version {
        Some(v) => bs58::encode(raw).with_check_version(v).into_vec(),
        None => bs58::encode(raw).with_check().into_vec(),
    };
    assert!(text.len() <= codec.max_encoded_len(raw.len()));
    if raw.len() <= 256 || cap_selector & 3 == 0 {
        assert_eq!(codec.encode(raw).into_vec(), text);
    }
    check_encode(codec, raw, &text, cap_selector);

    // Expected decoded payload for the frame we just encoded (no quadratic bs58::decode needed).
    let expected = match version {
        Some(v) => {
            let mut buf = Vec::with_capacity(raw.len() + 1);
            buf.push(v);
            buf.extend_from_slice(raw);
            buf
        }
        None => raw.to_vec(),
    };
    let expected_len = expected.len();
    check_decode_known(
        codec,
        &text,
        &Ok(expected),
        Some(expected_len),
        cap_selector,
    );

    // A valid checksum must reach the version check, including a missing version.
    let actual = version.or_else(|| raw.first().copied());
    let wrong_version = actual.unwrap_or(0).wrapping_add(1);
    check_decode_known(
        Base58::bitcoin().with_check_version(wrong_version),
        &text,
        &Err(Error::InvalidVersion {
            expected: wrong_version,
            actual,
        }),
        Some(expected_len),
        cap_selector.rotate_right(3),
    );

    let mut changed = text.clone();
    let at = cap_selector % changed.len();
    let digit = support::ALPHABET
        .iter()
        .position(|&c| c == changed[at])
        .unwrap();
    changed[at] = support::ALPHABET[(digit + 1 + (cap_selector >> 4) % 57) % 58];
    check_decode(codec, version, &changed, cap_selector.rotate_right(5));
    check_decode(codec, version, raw, cap_selector.rotate_right(7));
    if !raw.iter().all(|b| support::ALPHABET.contains(b)) {
        let mapped: Vec<u8> = raw
            .iter()
            .map(|&b| support::ALPHABET[b as usize % 58])
            .collect();
        check_decode(codec, version, &mapped, cap_selector.rotate_right(11));
    }
});

/// bs58 with checksum but without its version check, then our version rule. bs58
/// compares the version with `output[0]` even for empty data, which is then the first
/// checksum byte; we report a missing version instead.
fn oracle(text: &[u8], version: Option<u8>) -> Result<Vec<u8>, Error> {
    let data = bs58::decode(text)
        .with_check(None)
        .into_vec()
        .map_err(|error| match error {
            bs58::decode::Error::InvalidCharacter { index, .. }
            | bs58::decode::Error::NonAsciiCharacter { index } => Error::InvalidCharacter { index },
            bs58::decode::Error::NoChecksum => Error::MissingChecksum,
            bs58::decode::Error::InvalidChecksum { .. } => Error::InvalidChecksum,
            error => panic!("unexpected bs58 error: {error:?}"),
        })?;
    if let Some(expected) = version {
        let actual = data.first().copied();
        if actual != Some(expected) {
            return Err(Error::InvalidVersion { expected, actual });
        }
    }
    Ok(data)
}

fn check_encode_capacity(codec: Base58, data: &[u8], want: &[u8], capacity: usize) {
    let n = want.len();
    let mut output = vec![CANARY; capacity];
    let result = codec.encode(data).onto(&mut output).map(str::len);
    if capacity < n {
        assert_eq!(result, Err(BufferTooSmall), "encode into {capacity}");
    } else {
        assert_eq!(result, Ok(n), "encode into {capacity}");
        assert_eq!(&output[..n], want, "encoded text");
        assert!(
            output[n..].iter().all(|&b| b == CANARY),
            "encode: wrote past {n} of {capacity}"
        );
    }
}

fn check_encode(codec: Base58, data: &[u8], want: &[u8], selector: usize) {
    let n = want.len();
    check_encode_capacity(codec, data, want, n + (selector & 1) * 17);
    if n > 0 && selector & 7 == 0 {
        check_encode_capacity(codec, data, want, support::short_capacity(n, selector));
    }
}

fn check_decode_capacity(
    codec: Base58,
    text: &[u8],
    want: &Result<Vec<u8>, Error>,
    data_len: Option<usize>,
    capacity: usize,
) {
    let mut output = vec![CANARY; capacity];
    let result = codec
        .decode(text)
        .onto(&mut output)
        .map(|bytes| bytes.len());
    match want {
        Ok(bytes) if capacity >= bytes.len() => {
            let n = bytes.len();
            assert_eq!(result, Ok(n), "decode into {capacity}");
            assert_eq!(&output[..n], bytes, "decoded data");
            assert!(
                output[n..].iter().all(|&b| b == CANARY),
                "decode: wrote past {n} of {capacity}"
            );
        }
        Ok(_) => {
            assert_eq!(result, Err(Error::BufferTooSmall), "short decode");
        }
        Err(error) => {
            if result == Err(*error) {
                return;
            }
            // Capacity is checked before the checksum; for invalid characters the
            // precedence is unspecified. Compute `data_len` lazily so we avoid a second
            // quadratic `bs58::decode` unless the target actually reported `BufferTooSmall`.
            let short = match error {
                Error::InvalidCharacter { .. } => capacity < text.len(),
                _ => {
                    let frame_data_len = data_len.or_else(|| {
                        bs58::decode(text)
                            .into_vec()
                            .ok()
                            .and_then(|f| f.len().checked_sub(4))
                    });
                    frame_data_len.is_some_and(|len| capacity < len)
                }
            };
            assert!(
                short && result == Err(Error::BufferTooSmall),
                "{result:?}, expected {error:?}, capacity {capacity}"
            );
        }
    }
}

fn check_decode_known(
    codec: Base58,
    text: &[u8],
    want: &Result<Vec<u8>, Error>,
    data_len: Option<usize>,
    selector: usize,
) {
    if text.len() <= 256 || selector & 3 == 0 {
        assert_eq!(codec.decode(text).into_vec(), *want, "owned decode");
    }
    match want {
        Ok(bytes) => {
            let n = bytes.len();
            check_decode_capacity(codec, text, want, data_len, n + (selector & 1) * 17);
            if n > 0 && selector & 7 == 0 {
                let short = support::short_capacity(n, selector);
                check_decode_capacity(codec, text, want, data_len, short);
            }
        }
        Err(_) => {
            let len = text.len();
            let capacity = if len > 0 && selector & 7 == 0 {
                support::short_capacity(len, selector)
            } else {
                len + (selector & 1) * 17
            };
            check_decode_capacity(codec, text, want, data_len, capacity);
        }
    }
}

fn check_decode(codec: Base58, version: Option<u8>, text: &[u8], selector: usize) {
    let want = oracle(text, version);
    check_decode_known(codec, text, &want, None, selector);
}
