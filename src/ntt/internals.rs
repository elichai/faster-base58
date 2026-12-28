//! Comparison and tuning entry points; the root facade keeps their flattened names.

use super::{CACHED_LEAF, ENCODE_THRESHOLD, Kernels, Ntt};
use crate::dc;
use crate::encode::{self, Leaves};
use crate::{BufferTooSmall, Error};

pub(crate) mod cached;
pub(crate) mod owned;

/// NTT conversion crossover with IFMA, retained for explicit backend comparisons.
pub(crate) const ENCODE_IFMA_THRESHOLD: usize = 512;

fn encode_params() -> (usize, usize) {
    match crate::mul::ifma_threshold() {
        0 => (ENCODE_THRESHOLD, CACHED_LEAF),
        _ => (ENCODE_IFMA_THRESHOLD, CACHED_LEAF),
    }
}

impl Ntt {
    /// Own tables even when the `cache` feature is enabled, for cost comparisons.
    pub(crate) fn new_owned(kernels: Kernels) -> Self {
        Self {
            #[cfg(feature = "cache")]
            force_owned: true,
            ..Self::new(kernels)
        }
    }

    /// Select the table policy for an explicit comparison, without changing leaves.
    pub(super) fn with_cache(cached: bool, kernels: Kernels) -> Self {
        if cached {
            Self::new(kernels)
        } else {
            Self::new_owned(kernels)
        }
    }
}

/// [`owned::decode_ntt`], or with `cached` [`cached::decode_ntt_cached`], with
/// `threshold` and `prepared` in place of `THRESHOLD` and `PREPARED_THRESHOLD`.
///
/// # Errors
/// Returns [`Error::InvalidCharacter`] for a byte outside the alphabet, or
/// [`Error::BufferTooSmall`] if `output` cannot hold the decoded bytes.
pub fn decode_ntt_with(
    input: &[u8],
    output: &mut [u8],
    cached: bool,
    threshold: usize,
    prepared: usize,
) -> Result<usize, Error> {
    let ntt = Ntt::with_cache(cached, Kernels::best());
    let mut ntt = Ntt {
        threshold,
        prepared_threshold: prepared,
        ..ntt
    };
    // The leaves of the decoder it stands in for.
    if cached {
        dc::decode_with_leaf::<dc::BestLeaf>(input, output, &mut ntt)
    } else {
        dc::decode_with_leaf::<dc::HornerLeaf>(input, output, &mut ntt)
    }
}

/// [`cached::decode_ntt_cached`] with the portable kernels, compared with hand-written SIMD.
/// On aarch64 LLVM vectorizes the portable kernels with NEON itself, so this measures
/// hand-written against compiler-generated NEON, not SIMD against scalar code. The leaves
/// are those of [`cached::decode_ntt_cached`].
///
/// # Errors
/// Returns the same invalid-character and insufficient-buffer errors as
/// [`cached::decode_ntt_cached`].
pub fn decode_ntt_portable(input: &[u8], output: &mut [u8]) -> Result<usize, Error> {
    dc::decode_with_leaf::<dc::BestLeaf>(input, output, &mut Ntt::for_decode(Kernels::portable()))
}

/// [`cached::encode_ntt_cached`] with divide and conquer above `threshold` bytes and
/// leaves of at most `leaf` chunks, converted by `leaves`.
///
/// # Errors
/// Returns [`BufferTooSmall`] if `output` cannot hold the encoded string.
pub fn encode_ntt_with(
    input: &[u8],
    output: &mut [u8],
    threshold: usize,
    leaf: usize,
    leaves: Leaves,
) -> Result<usize, BufferTooSmall> {
    let m = &mut Ntt::new(Kernels::best());
    encode::encode_tuned(input, output, m, threshold, leaf, leaves)
}

/// [`cached::encode_ntt_cached`] with the portable kernels, as [`decode_ntt_portable`] is for
/// decoding: on aarch64 this compares hand-written with compiler-generated NEON.
///
/// # Errors
/// Returns [`BufferTooSmall`] if `output` cannot hold the encoded string.
pub fn encode_ntt_portable(input: &[u8], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    let m = &mut Ntt::new(Kernels::portable());
    let (threshold, leaf) = encode_params();
    encode::encode_tuned(input, output, m, threshold, leaf, Leaves::BEST)
}

/// Force the base-58³ multiplication tree, bypassing production size/CPU selection.
/// Inputs beyond its transform limit fall back to the division tree.
///
/// # Errors
/// Returns [`BufferTooSmall`] if `output` cannot hold the encoded string.
pub fn encode_radix(input: &[u8], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    let (zeros, x) = encode::split_zeros(input);
    super::radix::encode_with(zeros, x, output, Kernels::best())
        .unwrap_or_else(|| super::encode(zeros, x, output))
}

/// [`encode_radix`] with portable NTT kernels, including the division-tree fallback.
///
/// # Errors
/// Returns [`BufferTooSmall`] if `output` cannot hold the encoded string.
pub fn encode_radix_portable(input: &[u8], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    let (zeros, x) = encode::split_zeros(input);
    super::radix::encode_with(zeros, x, output, Kernels::portable())
        .unwrap_or_else(|| encode_ntt_portable(input, output))
}

/// Direct NTT multiplication `out = a * b` for differential fuzzing and tests.
///
/// Requires `out.len() == a.len() + b.len()`. Allocates exact garbage-filled scratch so
/// sanitizers catch scratch overruns. Setting `max_log` below the product's transform log
/// exercises the recursive split path on small operands.
pub fn ntt_mul(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    cached: bool,
    portable: bool,
    prepare: bool,
    max_log: Option<u32>,
) {
    use crate::dc::Multiplier as _;

    assert_eq!(out.len(), a.len() + b.len());
    if a.is_empty() || b.is_empty() {
        out.fill(0);
        return;
    }
    let kernels = if portable {
        Kernels::portable()
    } else {
        Kernels::best()
    };
    let mut ntt = Ntt::with_cache(cached, kernels);
    ntt.threshold = 1;
    ntt.prepared_threshold = 1;
    if let Some(cap) = max_log {
        ntt.max_log = cap.clamp(5, super::tables::MAX_LOG);
    }
    ntt.prepare(out.len());
    let mut scratch = alloc::vec![0xDEAD_BEEF_CAFE_BABEu64; ntt.scratch_len(a.len().max(b.len()))];
    if prepare {
        ntt.prepare_power(0, b, out.len());
        ntt.mul_power(out, a, 0, b, &mut scratch);
    } else {
        ntt.mul(out, a, b, &mut scratch);
    }
}

/// Direct wrapped NTT multiplication `out = a * b mod (β^L - 1)` for `L = out.len()`.
///
/// Requires `L.is_power_of_two() && L >= 4` and `2 * L <= 1 << MAX_LOG`. Both all-zero and
/// all-`u64::MAX` represent zero modulo `β^L - 1`.
pub fn ntt_mul_wrapped(
    out: &mut [u64],
    a: &[u64],
    b: &[u64],
    cached: bool,
    portable: bool,
    prepare: bool,
) {
    use crate::dc::Multiplier as _;

    let l = out.len();
    let max_l = 1usize << (super::tables::MAX_LOG - 1);
    assert!(
        l.is_power_of_two() && (4..=max_l).contains(&l),
        "wrapped length {l} must be a power of two in 4..={max_l}"
    );
    let kernels = if portable {
        Kernels::portable()
    } else {
        Kernels::best()
    };
    let mut ntt = Ntt::with_cache(cached, kernels);
    ntt.threshold = 1;
    ntt.prepared_threshold = 1;
    ntt.prepare(l);
    let mut scratch =
        alloc::vec![0xDEAD_BEEF_CAFE_BABEu64; ntt.wrapped_scratch_len(l, a.len().max(b.len()))];
    if prepare && b.len() <= l {
        ntt.prepare_power(0, b, l);
        ntt.mul_power_wrapped(out, a, 0, b, &mut scratch);
    } else {
        ntt.mul_wrapped(out, a, b, &mut scratch);
    }
}

#[cfg(feature = "__internals")]
pub(crate) mod diagnostics;
