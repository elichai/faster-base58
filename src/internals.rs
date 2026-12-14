//! Unstable backend selectors and measurement hooks, enabled by `__internals`.
//!
//! This is for differential tests, fuzzing and benchmarks. Prefer the crate's
//! [`crate::Base58`] in applications. These hooks may change
//! without compatibility guarantees; tuning parameters have backend-specific
//! preconditions documented on each function.

/// Matrix cache class: input limit in bytes/characters, initialized, panel count,
/// panel capacity bytes, coefficient count, coefficient capacity bytes.
pub type MatrixCacheClass = (usize, bool, usize, usize, usize, usize);

/// Effective OS-aware x86 selection after the compile-time fuzz ceiling.
/// Entries: SSE4.1, AVX2, AVX-512F, IFMA and VBMI.
#[cfg(all(fuzzing, target_arch = "x86_64", target_feature = "sse2"))]
pub fn fuzz_cpu_features() -> [bool; 5] {
    [
        crate::cpu::sse41(),
        crate::cpu::avx2(),
        crate::cpu::avx512f(),
        crate::cpu::ifma(),
        crate::cpu::vbmi(),
    ]
}

pub use crate::batched::decode_batched;
pub use crate::dc::{Multiplier, decode as decode_karatsuba, decode_with};
pub use crate::encode::dc::internals::{encode as encode_karatsuba, encode_karatsuba_with};
pub use crate::encode::matrix::encode_whole as encode_matrix_whole;
pub use crate::encode::matrix::fixed::portable::{encode_32_portable, encode_64_portable};
pub use crate::encode::matrix::internals::{
    encode_matrix, encode_matrix_portable, encode_matrix_with,
};
pub use crate::encode::{Leaves, encode_batched, encode_tuned};
pub use crate::matrix::internals::{decode_matrix, decode_matrix_portable};
pub use crate::mul::{fold_wrapped, ifma_threshold, mul_with, scratch_len};
#[cfg(all(feature = "constant-time", feature = "__internals"))]
pub use crate::ntt::radix::tree::{decode_ct_ntt, encode_ct_ntt};
#[cfg(feature = "__internals")]
pub use crate::ntt::{RadixCarryBench, WrappedCarryBench, radix_carry_bench};

/// Measurement hook for variable-time vs fixed-work binary addition.
pub fn add_carry_bench<const CT: bool>(a: &mut [u64], b: &[u64]) -> bool {
    crate::mul::add_assign_policy::<CT>(a, b)
}

/// Significant-byte range for general matrix encoding (`encode_matrix`).
pub const MATRIX_ENCODE_MIN_BYTES: usize = crate::encode::matrix::entry::MATRIX_MIN;
/// Maximum significant bytes supported by general matrix encoding.
pub const MATRIX_ENCODE_MAX_BYTES: usize = crate::encode::matrix::entry::MAX_INPUT;
/// Significant-character threshold below which `decode_matrix` uses the batched kernel.
pub const MATRIX_DECODE_MIN_CHARS: usize = crate::matrix::entry::MATRIX_MIN;
/// Maximum significant characters supported by general matrix decoding.
pub const MATRIX_DECODE_MAX_CHARS: usize = crate::matrix::entry::MAX_INPUT;

/// Significant-character threshold above which divide-and-conquer decoding splits.
#[must_use]
pub fn dc_decode_min_digits() -> usize {
    crate::dc::min_digits()
}
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
pub use crate::mul_ifma::{avx512::mul as ifma_mul, scratch_len as ifma_scratch_len};
pub use crate::no_alloc::encode as encode_no_alloc;
pub use crate::ntt::internals::{
    cached::{decode_ntt_cached, encode_ntt_cached},
    decode_ntt_portable, decode_ntt_with, encode_ntt_portable, encode_ntt_with, encode_radix,
    encode_radix_portable, ntt_mul, ntt_mul_wrapped,
    owned::{decode_ntt, encode_ntt},
};
#[cfg(feature = "__internals")]
pub use crate::{
    encode::matrix::internals::feature_only::{
        encode_matrix_cache_memory, fixed_matrix_table_bytes,
    },
    matrix::internals::feature_only::{decode_matrix_cache_memory, decode_matrix_forced},
    ntt::internals::diagnostics::{
        decode_ntt_same_leaves, encode_ntt_same_leaves, ntt_cache_memory,
    },
};

/// Heap-free decoding: the tiny or batched decoder, as used without `alloc`.
///
/// # Errors
/// Returns [`crate::Error::InvalidCharacter`] for a byte outside the alphabet, or
/// [`crate::Error::BufferTooSmall`] if `output` cannot hold the decoded bytes.
pub fn decode_no_alloc(input: &[u8], output: &mut [u8]) -> Result<usize, crate::Error> {
    Ok(crate::no_alloc::decode(input, output)?)
}
