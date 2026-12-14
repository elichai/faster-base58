//! Internal numeric conversion experiments. Public lengths select every level,
//! allocation, transform and power. No trimming or canonical prefix handling.
//! Only optimized builds without overflow instrumentation are audit candidates.

use super::{Arithmetic, Kernels, MAX_LOG, Plan};
use crate::ct::{self, Choice};
use crate::dc::Multiplier;
use crate::ntt::{Ntt, transform};
use alloc::vec::Vec;

// Low blocks come first. A 29-byte value and its scale 2^232 both fit in
// eight radix digits since 2^232 < 58^40. The inverse tree uses four limbs
// per 40 characters, since 58^40 < 2^256. Each doubling preserves strict
// room for the power and the low addend.
const BYTES: usize = 29;
const CHARS: usize = 40;
const DIGITS: usize = 8;
const LIMBS: usize = 4;
const _: () = {
    assert!(CHARS == 5 * DIGITS && DIGITS == 2 * LIMBS);
    // Square both sides to obtain the scale bounds above.
    assert!(1u128 << (4 * BYTES) < 58u128.pow((CHARS / 2) as u32));
    assert!(58u128.checked_pow((CHARS / 2) as u32).is_some());
};

fn width(blocks: usize) -> Option<usize> {
    (blocks <= (1 << MAX_LOG) / DIGITS).then(|| blocks.next_power_of_two())
}

fn radix_leaf(bytes: &[u8], digits: &mut [u32]) {
    for &byte in bytes {
        let mut carry = byte as u64;
        for d in &mut *digits {
            let x = (*d as u64) * 256 + carry;
            (carry, *d) = super::split_radix(x);
        }
    }
}

/// Numeric Bitcoin Base58 with 40 characters per started 29-byte block.
/// Returns None only for a public size above the transform limit.
/// Experimental, with no timing guarantee.
#[must_use]
pub fn encode_ct_ntt(input: &[u8]) -> Option<Vec<u8>> {
    let blocks = input.len().div_ceil(BYTES);
    let n = width(blocks)? * DIGITS;
    let mut digits = vec![0; n];
    for (bytes, dst) in input.rchunks(BYTES).zip(digits.as_chunks_mut::<DIGITS>().0) {
        radix_leaf(bytes, dst);
    }
    if n > DIGITS {
        combine_radix(&mut digits);
    }
    let mut text = Vec::with_capacity(blocks * CHARS);
    for &d in digits[..blocks * DIGITS].iter().rev() {
        const COLUMN: u32 = 58u32.pow(4);
        #[cfg(target_arch = "wasm32")]
        let (first, rest) = ct::split::<{ COLUMN as u64 }>(u64::from(d));
        #[cfg(not(target_arch = "wasm32"))]
        let (first, rest) = (d / COLUMN, d % COLUMN);
        text.push(ct::digit_to_ascii(first as u8));
        text.extend(ct::four_digits(rest));
    }
    Some(text)
}

fn combine_radix(digits: &mut [u32]) {
    let n = digits.len();
    let mut engine = Ntt::new(Kernels::best());
    engine.prepare(n / 2);
    engine.ensure_tables();
    let mut ar = Arithmetic {
        kernels: engine.kernels,
        tw: &engine.initialized_tables().tw,
        residues: &mut vec![0; 3 * n],
        tmp: &mut vec![0; n],
    };
    let mut spectrum = vec![0; 3 * n / 2];

    let mut power = vec![0; n / 2];
    power[0] = 1;
    radix_leaf(&[0; BYTES], &mut power[..DIGITS]);
    let mut m = DIGITS;
    while m < n {
        let len = 2 * m;
        let b = &power[..m];
        // A power-of-two plan is cyclic. Prepare only for repeated use.
        let fb =
            (len < n).then(|| ar.prepare(b, &mut spectrum[..3 * Plan::for_points(len).width()]));
        for pair in digits.chunks_exact_mut(len) {
            let w = ar.ntt_transform(&pair[m..], b, false, len, fb);
            ar.ntt_finish_policy(w, pair, m, true);
        }
        if len < n {
            let w = ar.ntt_transform(b, b, true, len, fb);
            ar.ntt_finish_policy(w, &mut power[..len], 0, true);
        }
        m = len;
    }
}

/// Numeric decoding into 32 big-endian bytes per started 40-character block.
/// None means an unsupported public length. Invalid bytes clear the returned
/// validity bit. Callers must disregard the bytes when validity is false.
/// Experimental, with no timing guarantee.
#[must_use]
pub fn decode_ct_ntt(input: &[u8]) -> Option<(Vec<u8>, Choice)> {
    let blocks = input.len().div_ceil(CHARS);
    let n = width(blocks)? * LIMBS;
    let mut limbs = vec![0; n];
    let mut valid = Choice::TRUE;
    for (chars, dst) in input.rchunks(CHARS).zip(limbs.as_chunks_mut::<LIMBS>().0) {
        let (bytes, ok) = ct::decode::<32, LIMBS>(chars);
        let mask = ok.to_u64_mask(); // Keep rejected blocks below the public radix power.
        valid &= ok;
        for (d, chunk) in dst.iter_mut().zip(bytes.as_rchunks::<8>().1.iter().rev()) {
            *d = u64::from_be_bytes(*chunk) & mask;
        }
    }
    if n > LIMBS {
        combine_binary(&mut limbs);
    }
    let mut out = Vec::with_capacity(blocks * 32);
    for d in limbs[..blocks * LIMBS].iter().rev() {
        out.extend(d.to_be_bytes());
    }
    Some((out, valid))
}

fn combine_binary(limbs: &mut [u64]) {
    let n = limbs.len();
    let mut engine = Ntt::new(Kernels::best());
    engine.prepare(n);
    engine.ensure_tables();
    // This experiment always uses transforms, including below the standard
    // dispatcher threshold. Reuse each non-root power across all siblings.
    engine.prepared_threshold = 0;
    let mut scratch = vec![0; 4 * n + 7]; // alignment slack and four buffers of 2*n i32 coefficients
    let mut product = vec![0; n];
    let mut power = vec![0; n / 2];
    power[0] = 1;
    for _ in 0..CHARS {
        let mut carry = 0;
        for d in &mut power[..LIMBS] {
            let v = *d as u128 * 58 + carry;
            *d = v as u64;
            carry = v >> 64;
        }
    }
    let mut m = LIMBS;
    while m < n {
        let len = 2 * m;
        let b = &power[..m];
        engine.power_data.clear();
        let prepared = if len < n {
            engine.prepare_operand(b, len)
        } else {
            None
        };
        let fb = prepared.as_ref().map(|f| (f, engine.power_data.as_slice()));
        let mut multiply = |a: &[u64], dst: &mut [u64]| {
            transform(
                dst,
                a,
                b,
                &mut scratch,
                engine.initialized_tables(),
                &engine.kernels,
                fb,
            );
        };
        for pair in limbs.chunks_exact_mut(len) {
            multiply(&pair[m..], &mut product[..len]);
            let _ = crate::mul::add_assign_policy::<true>(&mut product[..len], &pair[..m]);
            pair.copy_from_slice(&product[..len]);
        }
        if len < n {
            multiply(b, &mut product[..len]);
            power[..len].copy_from_slice(&product[..len]);
        }
        m = len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_block_limit() {
        let max = (1 << MAX_LOG) / DIGITS;
        assert_eq!(width(max), Some(max));
        assert_eq!(width(max + 1), None);
        assert_eq!(width(usize::MAX), None);
    }
}
