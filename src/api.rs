//! Automatic dispatch and output conveniences. Process-wide caches are opt-in.

#[cfg(feature = "alloc")]
use alloc::vec::Vec;

#[cfg(feature = "alloc")]
use crate::{BufferTooSmall, common::DecodeError};

#[inline]
#[cfg(feature = "alloc")]
pub(crate) fn encode(input: &[u8], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    match input.len() {
        32 => return crate::encode::matrix::fixed::encode_32(input.try_into().unwrap(), output),
        64 => return crate::encode::matrix::fixed::encode_64(input.try_into().unwrap(), output),
        0..22 => return crate::encode::encode_batched(input, output),
        _ => {}
    }
    let (zeros, x) = crate::encode::split_zeros(input);
    encode_parts(zeros, x, output)
}

#[inline(always)]
#[cfg(feature = "alloc")]
fn encode_parts(zeros: usize, x: &[u8], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    match encode_backend(x.len()) {
        EncodeBackend::Batched => crate::encode::batched::encode_parts(zeros, x, output),
        #[cfg(not(feature = "cache"))]
        EncodeBackend::Karatsuba { leaf } => crate::encode::dc::encode_parts::<
            crate::encode::dc::HornerLeaf,
        >(
            zeros, x, output, &mut crate::dc::Karatsuba, leaf
        ),
        #[cfg(feature = "cache")]
        EncodeBackend::Matrix => crate::encode::matrix::entry::encode(zeros, x, output),
        EncodeBackend::Ntt => crate::ntt::encode(zeros, x, output),
    }
}

#[inline]
#[cfg(feature = "alloc")]
pub(crate) fn encode_vec(input: &[u8]) -> Vec<u8> {
    if input.is_empty() {
        return Vec::new();
    }
    encode_vec_nonempty(input)
}

#[cfg(feature = "alloc")]
fn encode_vec_nonempty(input: &[u8]) -> Vec<u8> {
    debug_assert!(!input.is_empty());
    let (zeros, x) = crate::encode::split_zeros(input);
    if x.is_empty() {
        return vec![b'1'; zeros];
    }
    // Leading zeros take one character each; `max_encoded_len(x.len())` bounds only the
    // significant tail (and for 32/64-byte inputs, `zeros + max_encoded_len(x.len()) >= N`
    // because `max_encoded_len(len) >= len`).
    let mut output = vec![0; zeros.saturating_add(crate::encode::max_encoded_len(x.len()))];
    let len = match input.len() {
        32 => crate::encode::matrix::fixed::encode_32(input.try_into().unwrap(), &mut output),
        64 => crate::encode::matrix::fixed::encode_64(input.try_into().unwrap(), &mut output),
        1..22 => crate::encode::batched::encode_parts(zeros, x, &mut output),
        _ => encode_parts(zeros, x, &mut output),
    }
    .expect("zeros + max_encoded_len(x.len()) bounds the result");
    output.truncate(len);
    output
}

/// Backend for `bytes` significant input bytes. Shared by plain and checked encoding.
#[cfg(any(feature = "alloc", feature = "check"))]
pub(crate) enum EncodeBackend {
    Batched,
    #[cfg(all(feature = "alloc", not(feature = "cache")))]
    Karatsuba {
        leaf: usize,
    },
    #[cfg(feature = "cache")]
    Matrix,
    #[cfg(feature = "alloc")]
    Ntt,
}

#[cfg(any(feature = "alloc", feature = "check"))]
#[inline(always)]
pub(crate) fn encode_backend(bytes: usize) -> EncodeBackend {
    core::cfg_select! {
        not(feature = "alloc") => {
            let _ = bytes;
            EncodeBackend::Batched
        }
        feature = "cache" => {
            use crate::encode::matrix::entry::{IFMA_CAP, MATRIX_MIN, MAX_INPUT};
            if bytes < MATRIX_MIN {
                return EncodeBackend::Batched;
            }
            let cap = if crate::mul::ifma_threshold() != 0 {
                IFMA_CAP
            } else {
                MAX_INPUT
            };
            if bytes <= cap {
                EncodeBackend::Matrix
            } else {
                EncodeBackend::Ntt
            }
        }
        _ => {
            if bytes > crate::ntt::ENCODE_THRESHOLD {
                return EncodeBackend::Ntt;
            }
            // The smallest threshold first: shorter inputs skip CPU detection, which also
            // folds away for a constant length.
            if bytes <= crate::encode::dc::karatsuba::DC_IFMA_THRESHOLD {
                return EncodeBackend::Batched;
            }
            let (threshold, leaf) = crate::encode::dc::karatsuba::params();
            if bytes > threshold {
                EncodeBackend::Karatsuba { leaf }
            } else {
                EncodeBackend::Batched
            }
        }
    }
}

#[inline(always)]
#[cfg(feature = "alloc")]
pub(crate) fn decode(input: &[u8], output: &mut [u8]) -> Result<usize, DecodeError> {
    if input.len() <= 2 {
        return crate::batched::decode_short(input, output);
    }
    let (_, digits) = crate::common::split_zeros(input);
    decode_parts(input, digits, output)
}

/// Decodes `input`, whose significant characters are its suffix `digits`. Inlined into
/// the caller, so that a compile-time bound on the input length folds the selection
/// (`digits` is a subslice, so its length is bounded too). Every backend but batched is
/// entered through an out-of-line function.
#[inline(always)]
#[cfg(feature = "alloc")]
pub(crate) fn decode_parts(
    input: &[u8],
    digits: &[u8],
    output: &mut [u8],
) -> Result<usize, DecodeError> {
    let zeros = input.len() - digits.len();
    match decode_backend(digits.len()) {
        DecodeBackend::Batched => crate::batched::decode_parts(input, digits, output),
        #[cfg(all(
            feature = "alloc",
            not(feature = "cache"),
            not(target_arch = "wasm32"),
            not(all(
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            ))
        ))]
        DecodeBackend::Karatsuba => crate::dc::decode_parts::<crate::dc::HornerLeaf>(
            digits,
            zeros,
            output,
            &mut crate::dc::Karatsuba,
        ),
        #[cfg(feature = "cache")]
        DecodeBackend::Matrix => crate::matrix::entry::decode(input, zeros, output),
        DecodeBackend::Ntt => crate::ntt::decode(digits, zeros, output),
    }
}

/// Backend for `digits` significant characters. Shared by plain and checked decoding.
#[cfg(any(feature = "alloc", feature = "check"))]
pub(crate) enum DecodeBackend {
    Batched,
    /// Not on NEON or Wasm, whose batched limits leave no Karatsuba band.
    #[cfg(all(
        feature = "alloc",
        not(feature = "cache"),
        not(target_arch = "wasm32"),
        not(all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ))
    ))]
    Karatsuba,
    #[cfg(feature = "cache")]
    Matrix,
    #[cfg(feature = "alloc")]
    Ntt,
}

/// The shortest batched limit of any target: four IFMA leaves.
#[cfg(all(feature = "alloc", not(feature = "cache")))]
const IFMA_LIMIT: usize = 2 * crate::dc::IFMA_LEAF * crate::common::CHUNK;
#[cfg(all(feature = "alloc", not(feature = "cache")))]
const IFMA_LIMIT_END: usize = IFMA_LIMIT + 1;

/// Selects by length band first. CPU checks run only inside the bands that need them, so
/// shorter inputs, and inputs whose length has a compile-time bound, skip them.
///
/// With short leaves (Wasm, IFMA) the tree wins from four leaves: Karatsuba took 1.07x
/// the batched time at 1224 digits and 0.85x at 1311 on Zen 5, and the NTT decoder 1.07x
/// at 2447 digits and 0.94-0.97x at 2622 under V8. On M5 Karatsuba took 1.14-1.22x at
/// 6.6-8.4 thousand digits, and the NTT decoder 1.01x at 7167 digits and 0.97x at 7342.
/// Under V8 with SIMD128 the NTT decoder took 0.56-0.83x Karatsuba's time from 3496
/// digits; scalar Wasm Karatsuba was up to 7% faster at 3496-4195 digits, the NTT decoder
/// from 4545 (0.95x at 5594).
#[cfg(any(feature = "alloc", feature = "check"))]
#[inline(always)]
pub(crate) fn decode_backend(digits: usize) -> DecodeBackend {
    use DecodeBackend::*;
    core::cfg_select! {
        not(feature = "alloc") => {
            let _ = digits;
            Batched
        }
        feature = "cache" => {
            match digits {
                0..=575 => Batched,
                576..=5632 => core::cfg_select! {
                    any(
                        all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"),
                        target_arch = "wasm32",
                    ) => Matrix,
                    all(target_arch = "x86_64", target_feature = "sse2") => {
                        if digits <= 1023 {
                            Batched
                        } else {
                            let ifma = crate::mul::ifma_threshold() != 0;
                            if ifma && digits > 5120 {
                                Ntt
                            } else if ifma && cfg!(target_feature = "avx2") {
                                // IFMA hosts compiled with AVX2 decode batched through 5120.
                                Batched
                            } else if crate::cpu::sse41() {
                                Matrix
                            } else {
                                Batched
                            }
                        }
                    }
                    _ => Batched,
                },
                _ => Ntt,
            }
        }
        _ => {
            match digits {
                0..=IFMA_LIMIT => Batched,
                IFMA_LIMIT_END..=5632 => core::cfg_select! {
                    all(target_arch = "aarch64", target_endian = "little", target_feature = "neon") => Batched,
                    target_arch = "wasm32" => {
                        if digits <= 2 * crate::dc::WASM_LEAF * crate::common::CHUNK {
                            Batched
                        } else {
                            Ntt
                        }
                    }
                    _ => {
                        if digits <= 5120 && crate::mul::ifma_threshold() == 0 {
                            Batched
                        } else {
                            Karatsuba
                        }
                    }
                },
                _ => core::cfg_select! {
                    all(target_arch = "aarch64", target_endian = "little", target_feature = "neon") => {
                        if digits <= 7250 { Batched } else { Ntt }
                    }
                    _ => Ntt,
                },
            }
        }
    }
}

#[cfg(not(feature = "alloc"))]
pub(crate) use crate::no_alloc::{decode, encode};

#[inline]
#[cfg(feature = "alloc")]
pub(crate) fn decode_vec(input: &[u8]) -> Result<Vec<u8>, DecodeError> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    decode_vec_nonempty(input)
}

#[cfg(feature = "alloc")]
fn decode_vec_nonempty(input: &[u8]) -> Result<Vec<u8>, DecodeError> {
    debug_assert!(!input.is_empty());
    if input.len() <= 2 {
        let mut output = vec![0; input.len()];
        let len = decode(input, &mut output)?;
        output.truncate(len);
        return Ok(output);
    }
    let (zeros, digits) = crate::common::split_zeros(input);
    let mut output = vec![0; zeros + decoded_capacity(digits.len())];
    let len = decode_parts(input, digits, output.as_mut_slice())?;
    output.truncate(len);
    Ok(output)
}

#[cfg(any(feature = "alloc", kani))]
fn decoded_capacity(digits: usize) -> usize {
    // 58^64 < 256^47; separate floors keep this above 47*digits/64 without overflow.
    digits - digits / 4 - digits / 64
}

#[cfg(kani)]
mod capacity_proofs {
    use super::decoded_capacity;

    #[kani::proof]
    fn decoded_capacity_bounds_every_usize() {
        let digits: usize = kani::any();
        let bound = decoded_capacity(digits);
        assert!(bound <= digits);
        assert!(bound as u128 * 64 >= digits as u128 * 47);
    }

    #[kani::proof]
    fn decoded_capacity_is_within_one_byte_of_ceil47() {
        let digits: usize = kani::any();
        let bound = decoded_capacity(digits);
        let ceil = (digits as u128 * 47).div_ceil(64);
        assert!(bound as u128 <= ceil + 1);
    }

    #[kani::proof]
    fn decoded_capacity_prefix_sum_never_overflows() {
        let digits: usize = kani::any();
        let zeros: usize = kani::any();
        kani::assume(zeros <= usize::MAX - digits);
        let capacity = zeros + decoded_capacity(digits);
        assert!(capacity <= zeros + digits);
    }
}
