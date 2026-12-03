//! Structured inputs keep native IFMA hosts above their NTT thresholds.
//!
//! `raw[0]` is a dedicated control byte and `&raw[1..]` is the payload seed so
//! mutating payload bytes does not jump between widths, modes, or backends.

#![allow(
    dead_code,
    reason = "Each structured target uses a subset of these generators"
)]

pub const WIDTH: usize = 65_537;
/// Optional leading-zero prefix prepended by full-width encode targets without shrinking
/// the significant payload below NTT thresholds.
pub const ENCODE_LEADING_ZEROS: usize = 1024;

/// Split a structured fuzz input into its control byte and payload slice.
pub fn split_control(raw: &[u8]) -> (u8, &[u8]) {
    raw.split_first()
        .map_or((0, &[]), |(&control, payload)| (control, payload))
}

pub fn expand(raw: &[u8]) -> Vec<u8> {
    expand_controlled(raw, WIDTH).1
}

/// Expand `&raw[1..]` to `width` bytes using `raw[0]` bit 6 to select a deterministic
/// SplitMix64 nonperiodic tail vs periodic repetition. Returns `(control, expanded)`.
pub fn expand_controlled(raw: &[u8], width: usize) -> (u8, Vec<u8>) {
    let (control, payload) = split_control(raw);
    (control, expand_payload(control & 0x40 != 0, payload, width))
}

/// Expand `&raw[1..]` to `width` significant bytes, prepending [`ENCODE_LEADING_ZEROS`] zero
/// bytes when `control & leading_zero_mask != 0`.
pub fn encode_input(raw: &[u8], width: usize, leading_zero_mask: u8) -> (u8, Vec<u8>) {
    let (control, payload) = split_control(raw);
    let zeros = if control & leading_zero_mask != 0 {
        ENCODE_LEADING_ZEROS
    } else {
        0
    };
    let mut out = vec![0u8; zeros + width];
    let significant = expand_payload(control & 0x40 != 0, payload, width);
    out[zeros..].copy_from_slice(&significant);
    (control, out)
}

/// Expand `payload` to `width` bytes, either repeating it or filling from a deterministic
/// SplitMix64 stream seeded from `payload` with `payload` overlaid at the start.
pub fn expand_payload(nonperiodic: bool, payload: &[u8], width: usize) -> Vec<u8> {
    assert!(width > 0);
    let mut input = vec![0xA5; width];
    if nonperiodic {
        let mut state = payload
            .iter()
            .fold(0xcbf2_9ce4_8422_2325u64, |state, &byte| {
                (state ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
            });
        for chunk in input.chunks_mut(8) {
            // SplitMix64: use wrapping arithmetic even in the checked fuzz build.
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut word = state;
            word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            let bytes = (word ^ (word >> 31)).to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        let n = payload.len().min(width);
        input[..n].copy_from_slice(&payload[..n]);
    } else if !payload.is_empty() {
        for chunk in input.chunks_mut(payload.len()) {
            chunk.copy_from_slice(&payload[..chunk.len()]);
        }
    }
    // Full width keeps the current native IFMA thresholds from avoiding transforms.
    input[0] |= 0x80;
    input
}

/// A large valid Base58 string, with `raw[0]` bit 7 selecting 2 MiB vs 128 KiB, bit 6
/// selecting nonperiodic expansion, and bit 5 adding a quarter-width leading-zero run.
/// Bits 0..5 are left free for backend selection.
pub fn decode_input(raw: &[u8]) -> (u8, Vec<u8>) {
    const ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let (control, payload) = split_control(raw);
    let width = if control & 0x80 != 0 {
        1 << 21
    } else {
        1 << 17
    };
    let mut input = expand_payload(control & 0x40 != 0, payload, width);
    for byte in &mut input {
        *byte = ALPHABET[usize::from(*byte) % 58];
    }
    let zeros = if control & 0x20 != 0 { width / 4 } else { 0 };
    input[..zeros].fill(b'1');
    input[zeros] = b'z';
    (control, input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_zero_periodic_and_oversized_raw_inputs_stay_full_width() {
        for raw in [
            vec![],
            vec![0],
            vec![0, 1, 2, 255],
            [vec![0], vec![0x1A; 8192]].concat(),
            [vec![0], (0..WIDTH + 1).map(|i| i as u8).collect()].concat(),
        ] {
            let payload = raw.get(1..).unwrap_or(&[]);
            let input = expand(&raw);
            assert_eq!(input.len(), WIDTH);
            assert_eq!(input[0].leading_zeros(), 0);
            for (i, &actual) in input.iter().enumerate() {
                let expected = if payload.is_empty() {
                    0xA5
                } else {
                    payload[i % payload.len()]
                };
                assert_eq!(actual, if i == 0 { expected | 0x80 } else { expected });
            }
        }
    }

    #[test]
    fn pseudorandom_mode_is_reproducible_nonperiodic_and_preserves_payload_bytes() {
        let raw = [0x40, 1, 2, 3];
        let input = expand(&raw);
        assert_eq!(input, expand(&raw));
        assert_eq!(&input[..3], &[0x81, 2, 3]);
        assert_ne!(&input[8..16], &input[16..24]);
        assert_ne!(&input[8..24], &expand(&[0x40, 1, 2, 4])[8..24]);
        assert_eq!(input.len(), WIDTH);
        assert_ne!(input[0] & 0x80, 0);
    }

    #[test]
    fn expansion_handles_short_tails_and_raw_inputs_larger_than_the_output() {
        for width in [1, 7, 8, 9, 128] {
            for raw in [vec![], vec![0x40], vec![0x40, 1], vec![0x40; 129]] {
                let (control, input) = expand_controlled(&raw, width);
                assert_eq!(control, raw.first().copied().unwrap_or(0));
                assert_eq!(input.len(), width);
                assert_ne!(input[0] & 0x80, 0);
                assert_eq!(input, expand_controlled(&raw, width).1);
            }
        }
    }

    #[test]
    fn large_decode_inputs_preserve_width_alphabet_and_orthogonal_backend_bits() {
        for control in [0, 0x20, 0x40, 0x80, 0xA0, 0xC0, 0xE0] {
            let (got_control, input) = decode_input(&[control, 1, 2]);
            assert_eq!(got_control, control);
            let width = if control & 0x80 != 0 {
                1 << 21
            } else {
                1 << 17
            };
            assert_eq!(input.len(), width);
            assert!(input.iter().all(|b| {
                b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz".contains(b)
            }));
            let zeros = input.iter().take_while(|&&b| b == b'1').count();
            assert_eq!(zeros, if control & 0x20 != 0 { width / 4 } else { 0 });
            // Changing low backend-selector bits leaves the expanded payload identical.
            assert_eq!(decode_input(&[control | 3, 1, 2]).1, input);
        }
    }

    #[test]
    fn encode_input_prepends_leading_zeros_without_shrinking_significant_width() {
        for mask in [0x20u8, 0x80] {
            let (c0, plain) = encode_input(&[0x03, 1, 2], 128, mask);
            let (c1, prefixed) = encode_input(&[mask | 0x03, 1, 2], 128, mask);
            assert_eq!((c0, c1), (0x03, mask | 0x03));
            assert_eq!(plain.len(), 128);
            assert_ne!(plain[0] & 0x80, 0);
            assert_eq!(prefixed.len(), ENCODE_LEADING_ZEROS + 128);
            assert!(prefixed[..ENCODE_LEADING_ZEROS].iter().all(|&b| b == 0));
            assert_eq!(&prefixed[ENCODE_LEADING_ZEROS..], &plain[..]);
        }
    }
}
