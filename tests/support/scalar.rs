//! Small, independent radix oracle. No converter or bigint backend is called.
//!
//! Numeric values must fit in u128; an arbitrary leading-zero prefix is allowed.

pub const ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// O(1) alphabet lookup table (`0..58` for valid digits, `0xFF` otherwise).
pub const DIGIT: [u8; 256] = {
    let mut table = [0xFF; 256];
    let mut i = 0;
    while i < 58 {
        table[ALPHABET[i] as usize] = i as u8;
        i += 1;
    }
    table
};

pub fn encode(input: &[u8]) -> Option<Vec<u8>> {
    let zeros = input.iter().take_while(|&&byte| byte == 0).count();
    let significant = &input[zeros..];
    if significant.len() > 16 {
        return None;
    }
    let mut value = significant
        .iter()
        .fold(0u128, |n, &byte| (n << 8) | byte as u128);
    let mut digits = Vec::new();
    while value != 0 {
        digits.push(ALPHABET[(value % 58) as usize]);
        value /= 58;
    }
    let mut result = vec![b'1'; zeros];
    result.extend(digits.into_iter().rev());
    Some(result)
}

pub fn decode(input: &[u8]) -> Option<Result<Vec<u8>, usize>> {
    let mut value = Some(0u128);
    for (index, &byte) in input.iter().enumerate() {
        let digit = DIGIT[usize::from(byte)];
        if digit >= 58 {
            return Some(Err(index));
        }
        value = value.and_then(|n| n.checked_mul(58)?.checked_add(u128::from(digit)));
    }
    // Still scan for invalid bytes after overflow: validation and numeric range
    // are separate properties, and error indices count bytes.
    let value = value?;
    let zeros = input.iter().take_while(|&&byte| byte == b'1').count();
    let bytes = value.to_be_bytes();
    let first = bytes
        .iter()
        .position(|&byte| byte != 0)
        .unwrap_or(bytes.len());
    let mut result = vec![0; zeros];
    result.extend_from_slice(&bytes[first..]);
    Some(Ok(result))
}

/// Deterministic fuzz control independent of pointer width. Mixes length, prefix, and
/// suffix with a non-cancelling hash so palindromic/constant inputs do not collapse to 0
/// and long inputs still vary positions after byte 255.
pub fn selector(input: &[u8]) -> usize {
    let mut hash = 0x811c_9dc5u32 ^ (input.len() as u32);
    hash = hash.wrapping_mul(0x0100_0193);
    for &byte in input.iter().take(4).chain(input.iter().rev().take(4)) {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85eb_ca6b);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xc2b2_ae35);
    hash ^= hash >> 16;
    hash as usize
}

#[cfg(test)]
mod tests {
    #[allow(
        unused_imports,
        reason = "Benchmarks compile this module without the test harness"
    )]
    use super::*;

    #[test]
    fn vectors_and_range_are_explicit() {
        for (bytes, text) in [
            (&b""[..], &b""[..]),
            (&[0][..], &b"1"[..]),
            (&[0, 0, 1][..], &b"112"[..]),
            (&[57][..], &b"z"[..]),
            (&[58][..], &b"21"[..]),
        ] {
            assert_eq!(encode(bytes), Some(text.to_vec()));
            assert_eq!(decode(text), Some(Ok(bytes.to_vec())));
        }
        assert!(encode(&[1; 17]).is_none());
        assert!(decode("z".repeat(23).as_bytes()).is_none());
        assert_eq!(
            decode(format!("{}é", "z".repeat(23)).as_bytes()),
            Some(Err(23))
        );
        assert_eq!(decode(b"12\x80"), Some(Err(2)));
        assert_eq!(encode(&[0; 64]), Some(vec![b'1'; 64]));
    }

    #[test]
    fn selector_varies_palindromes_and_late_bytes() {
        let base = vec![0u8; 1024];
        let mut late = base.clone();
        late[1021] = 1;
        assert_ne!(selector(&late), selector(&base));
        assert_ne!(selector(&[b'z'; 64]), 0);
        assert_ne!(selector(&[b'z'; 64]), selector(&[b'z'; 65]));
        assert!(
            (1020..1030).any(|len| selector(&vec![0u8; len]) % (len + 1) > 255),
            "selector should reach positions after byte 255"
        );
    }
}
