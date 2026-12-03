#![no_main]

#[path = "../isa.rs"]
mod isa;

use faster_base58::internals::{
    fold_wrapped, ifma_threshold, mul_with, ntt_mul, ntt_mul_wrapped, scratch_len,
};
use libfuzzer_sys::fuzz_target;
use malachite_base::num::conversion::traits::PowerOf2Digits;
use malachite_nz::natural::Natural;

// Up to 2,048 total u64 limbs across both operands: covers schoolbook, Karatsuba (32),
// IFMA (12..384), unbalanced mul_blocks, NTT transforms, CRT, split, and wrapped products.
const MAX_INPUT_BYTES: usize = 16_384;
const POISON_OUT: u64 = 0xA5A5_A5A5_A5A5_A5A5;
const POISON_SCRATCH: u64 = 0xDEAD_BEEF_CAFE_BABE;

fn bytes_to_limbs(bytes: &[u8]) -> Vec<u64> {
    let mut limbs = Vec::with_capacity(bytes.len().div_ceil(8));
    for chunk in bytes.chunks(8) {
        let mut buf = [0u8; 8];
        buf[..chunk.len()].copy_from_slice(chunk);
        limbs.push(u64::from_le_bytes(buf));
    }
    limbs
}

/// Normalize the dual zero representation of modulo `β^L - 1` (`all u64::MAX == 0`).
fn normalize_wrapped(limbs: &mut [u64]) {
    if limbs.iter().all(|&x| x == u64::MAX) {
        limbs.fill(0);
    }
}

fn oracle_mul(a: &[u64], b: &[u64]) -> Vec<u64> {
    let na = Natural::from_power_of_2_digits_asc(64, a.iter().copied()).unwrap();
    let nb = Natural::from_power_of_2_digits_asc(64, b.iter().copied()).unwrap();
    let mut want: Vec<u64> = (na * nb).to_power_of_2_digits_asc(64);
    want.resize(a.len() + b.len(), 0);
    want
}

fuzz_target!(init: isa::init(), |raw: &[u8]| {
    if raw.len() > MAX_INPUT_BYTES {
        return;
    }
    let control = raw.first().copied().unwrap_or(0);
    let ratio = raw.get(1).copied().unwrap_or(128);
    let payload = raw.get(2..).unwrap_or(&[]);

    let cached = control & 1 != 0;
    let portable = control & 2 != 0;
    let prepare = control & 4 != 0;
    let force_split = control & 8 != 0;
    let squaring = control & 16 != 0;

    let (a_buf, b_buf) = if squaring {
        // Keep `a.len() + b.len() <= 2,048` limbs when squaring too.
        let half = payload.len().min(MAX_INPUT_BYTES / 2);
        (bytes_to_limbs(&payload[..half]), Vec::new())
    } else {
        let split = payload.len() * usize::from(ratio) / 255;
        (
            bytes_to_limbs(&payload[..split]),
            bytes_to_limbs(&payload[split..]),
        )
    };
    let a: &[u64] = &a_buf;
    // Pass the exact same slice when squaring so `Prepared::is(a)` triggers the square path.
    let b: &[u64] = if squaring { &a_buf } else { &b_buf };
    let out_len = a.len() + b.len();
    let want = oracle_mul(a, b);

    // 1. Direct mul_with (schoolbook, Karatsuba, mul_blocks, and native IFMA if supported).
    let t = ifma_threshold();
    let mut out = vec![POISON_OUT; out_len];
    let mut scratch = vec![POISON_SCRATCH; scratch_len(a.len().max(b.len()))];
    mul_with(&mut out, a, b, &mut scratch, t);
    assert_eq!(out, want, "mul_with(t={t}) on {}x{}", a.len(), b.len());

    // On IFMA hosts, also exercise the portable Karatsuba/schoolbook path (`t = 0`).
    if t != 0 && portable {
        out.fill(POISON_OUT);
        scratch.fill(POISON_SCRATCH);
        mul_with(&mut out, a, b, &mut scratch, 0);
        assert_eq!(out, want, "mul_with(t=0) on {}x{}", a.len(), b.len());
    }

    // 2. Direct NTT multiplication (cached/owned, SIMD/portable, prepared/unprepared, split).
    // Bound split depth to 1-2 levels (4 or 16 leaves) relative to `out_len` so large
    // operands do not trigger exponential 4-way recursion down to 8-limb leaves.
    let full_log = (2 * out_len).max(8).next_power_of_two().trailing_zeros();
    let max_log = force_split.then(|| full_log.saturating_sub(1 + u32::from((control >> 5) & 1)).max(5));
    out.fill(POISON_OUT);
    ntt_mul(&mut out, a, b, cached, portable, prepare, max_log);
    assert_eq!(
        out,
        want,
        "ntt_mul(cached={cached}, portable={portable}, prepare={prepare}, max_log={max_log:?}) on {}x{}",
        a.len(),
        b.len()
    );

    // 3. Direct wrapped NTT multiplication modulo `β^L - 1`.
    let wrap_len = 4usize << ((control >> 5) & 7);
    let mut want_wrapped = vec![0u64; wrap_len];
    fold_wrapped(&mut want_wrapped, &want);
    normalize_wrapped(&mut want_wrapped);

    let mut got_wrapped = vec![POISON_OUT; wrap_len];
    ntt_mul_wrapped(&mut got_wrapped, a, b, cached, portable, prepare);
    normalize_wrapped(&mut got_wrapped);
    assert_eq!(
        got_wrapped,
        want_wrapped,
        "ntt_mul_wrapped(L={wrap_len}, cached={cached}, portable={portable}, prepare={prepare}) on {}x{}",
        a.len(),
        b.len()
    );
});
