#![cfg_attr(not(test), no_main)]

#[path = "../../tests/support/mod.rs"]
mod support;

#[cfg(not(test))]
use libfuzzer_sys::fuzz_target;
#[path = "../isa.rs"]
mod isa;

// Match the encoded-length budget of encode_all: currently 89,502 raw bytes.
// Inserted invalid bytes or multi-byte UTF-8 sequences can extend it by 1-4 bytes.
#[cfg(not(test))]
const MAX_INPUT_BYTES: usize = faster_base58::Base58::bitcoin().max_encoded_len(64 * 1024 + 1);

fn check_decode_array<const N: usize>(input: &[u8], want: &Result<Vec<u8>, usize>) {
    use faster_base58::{Base58, Error};

    let result = Base58::bitcoin().decode(input).into_array::<N>();
    match want {
        Ok(bytes) if bytes.len() == N => {
            assert_eq!(
                result.as_ref().map(|array| array.as_slice()),
                Ok(bytes.as_slice()),
                "array output"
            );
        }
        Ok(bytes) if bytes.len() < N => assert_eq!(
            result,
            Err(Error::InvalidLength {
                expected: N,
                actual: bytes.len()
            }),
            "array length"
        ),
        Ok(_) => assert_eq!(result, Err(Error::BufferTooSmall), "array short buffer"),
        Err(index) => {
            let invalid = Err(Error::InvalidCharacter { index: *index });
            // Error precedence is unspecified when the buffer is also too small.
            assert!(
                result == invalid || (N < input.len() && result == Err(Error::BufferTooSmall)),
                "array: {result:?}, expected invalid byte {index}, capacity {N}"
            );
        }
    }
}

fn check_decode_array_prefix(input: &[u8], selector: usize) {
    // Keep the additional oracle work bounded even for the largest fuzz inputs.
    let input = &input[..input.len().min(129)];
    let want = support::oracle_decode_bytes(input);
    match selector % 4 {
        0 => check_decode_array::<0>(input, &want),
        1 => check_decode_array::<1>(input, &want),
        2 => check_decode_array::<32>(input, &want),
        _ => check_decode_array::<64>(input, &want),
    }
}

#[cfg(not(test))]
fuzz_target!(init: isa::init(), |data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let selector = support::scalar::selector(data);
    check_decode_array_prefix(data, selector);
    // Feed raw bytes directly to every backend (no UTF-8 validation or lossy rewriting,
    // so lone 0x80..=0xFF bytes reach every decoder).
    let raw_want = support::oracle_decode(data);
    support::fuzz_decode_as(data, &raw_want, selector);

    // If `data` was already all valid Base58 digits, `raw_want` is `Ok` and every backend
    // already decoded it; otherwise map bytes into the alphabet so every input exercises
    // full valid conversions.
    let mut valid = if raw_want.is_ok() {
        data.to_vec()
    } else {
        let mapped: Vec<u8> = data
            .iter()
            .map(|&byte| support::ALPHABET[byte as usize % 58])
            .collect();
        check_decode_array_prefix(&mapped, selector);
        support::fuzz_decode(&mapped, selector);
        mapped
    };

    let at = (selector >> 4) % (valid.len() + 1);
    // Include raw invalid bytes (0x00, 0x80, 0xFF) and multi-byte UTF-8 sequences;
    // the expected error is the byte offset `at`. Use disjoint selector bits so every
    // invalid byte/sequence sees exact, slack, and short-buffer capacities.
    const INVALID: [&[u8]; 10] = [
        b"\x00",
        b"0",
        b"O",
        b"I",
        b"l",
        b"\x80",
        b"\xff",
        "é".as_bytes(),
        "中".as_bytes(),
        "🦀".as_bytes(),
    ];
    let bad = INVALID[(selector >> 8) % INVALID.len()];
    valid.splice(at..at, bad.iter().copied());
    support::fuzz_decode_as(&valid, &Err(at), selector.rotate_right(13));
});

#[cfg(test)]
mod tests {
    use super::{check_decode_array, check_decode_array_prefix};

    #[test]
    fn array_fuzz_assertions_cover_lengths_and_invalid_bytes() {
        check_decode_array::<0>(b"", &Ok(vec![]));
        check_decode_array::<1>(b"2", &Ok(vec![1]));
        check_decode_array::<32>(&[b'1'; 32], &Ok(vec![0; 32]));
        check_decode_array::<64>(&[b'1'; 64], &Ok(vec![0; 64]));
        check_decode_array::<32>(b"2", &Ok(vec![1]));
        check_decode_array::<1>(b"112", &Ok(vec![0, 0, 1]));
        check_decode_array::<0>(b"1", &Ok(vec![0]));
        check_decode_array::<64>(b"12\xff", &Err(2));
        check_decode_array::<1>(b"112\xff", &Err(3));
    }

    #[test]
    fn array_fuzz_prefix_covers_every_capacity_and_stops_before_invalid_suffix() {
        let mut input = vec![b'1'; 129];
        input.push(0xff);
        for selector in 0..4 {
            check_decode_array_prefix(b"", selector);
            check_decode_array_prefix(b"2", selector);
            check_decode_array_prefix(&[b'1'; 32], selector);
            check_decode_array_prefix(&[b'1'; 64], selector);
            check_decode_array_prefix(&input, selector);
            check_decode_array_prefix(b"12\xff", selector);
        }
    }

    #[test]
    #[should_panic(expected = "array output")]
    fn array_fuzz_assertions_reject_wrong_output() {
        check_decode_array::<1>(b"2", &Ok(vec![2]));
    }

    #[test]
    #[should_panic(expected = "invalid byte")]
    fn array_fuzz_assertions_reject_wrong_invalid_index() {
        check_decode_array::<64>(b"12\xff", &Err(1));
    }
}
