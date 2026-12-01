//! Portable NTT kernels compiled for detected x86 target features.

use super::portable::{
    fold_sub, forward, forward_nega, garner, halves, inverse, inverse_nega, load, load_add, pair,
    pointwise, square,
};
use super::tables::{Prime, Twiddles};

/// The auxiliary kernels compiled for `$feature`, paired with caller-supplied transforms
/// and pointwise products.
macro_rules! aux_kernels {
    ($feature:literal, $forward:expr, $forward_nega:expr, $inverse:expr, $inverse_nega:expr, $pointwise:expr, $square:expr) => {{
        #[target_feature(enable = $feature)]
        fn tf_load(dst: &mut [i32], limbs: &[u64], p: Prime) {
            load(dst, limbs, p)
        }
        #[target_feature(enable = $feature)]
        fn tf_garner(r: [&mut [i32]; 3]) {
            garner(r)
        }
        #[target_feature(enable = $feature)]
        fn tf_load_add(dst: &mut [i32], limbs: &[u64], p: Prime, sub: bool) {
            load_add(dst, limbs, p, sub)
        }
        #[target_feature(enable = $feature)]
        fn tf_fold_sub(dst: &mut [i32], src: &[i32], start: usize, neg: bool, p: Prime) {
            fold_sub(dst, src, start, neg, p)
        }
        #[target_feature(enable = $feature)]
        fn tf_halves(lo: &mut [i32], hi: &mut [i32], p: Prime) {
            halves(lo, hi, p)
        }
        #[target_feature(enable = $feature)]
        fn tf_pair(r: &mut [i32], m: usize, p: Prime) {
            pair(r, m, p)
        }
        // The closures adapt these functions to the table's safe pointers. A table of
        // `unsafe fn` pointers without them measured neutral (Zen 5, aligned builds,
        // within 2%): a kernel call does thousands of coefficients.
        super::Kernels {
            // SAFETY: built only after detecting $feature.
            load: |d, l, p| unsafe { tf_load(d, l, p) },
            forward: $forward,
            forward_nega: $forward_nega,
            inverse: $inverse,
            inverse_nega: $inverse_nega,
            pointwise: $pointwise,
            square: $square,
            // SAFETY: built only after detecting $feature.
            garner: |r| unsafe { tf_garner(r) },
            // SAFETY: built only after detecting $feature.
            load_add: |d, l, p, sub| unsafe { tf_load_add(d, l, p, sub) },
            // SAFETY: built only after detecting $feature.
            fold_sub: |d, s, at, neg, p| unsafe { tf_fold_sub(d, s, at, neg, p) },
            // SAFETY: built only after detecting $feature.
            halves: |lo, hi, p| unsafe { tf_halves(lo, hi, p) },
            // SAFETY: built only after detecting $feature.
            pair: |r, m, p| unsafe { tf_pair(r, m, p) },
        }
    }};
}

/// Auxiliary kernels compiled for AVX-512F, combined with `avx512.rs`'s hand-written
/// transforms so auto-vectorized AVX-512F transforms are not emitted as dead code.
///
/// # Safety
///
/// The CPU must support AVX-512F.
pub(super) unsafe fn avx512_with(
    forward: fn(&mut [i32], Prime, &Twiddles),
    forward_nega: fn(&mut [i32], Prime, &Twiddles),
    inverse: fn(&mut [i32], Prime, &Twiddles),
    inverse_nega: fn(&mut [i32], Prime, &Twiddles),
    pointwise: fn(&mut [i32], &[i32], Prime),
    square: fn(&mut [i32], Prime),
) -> super::Kernels {
    aux_kernels!(
        "avx512f",
        forward,
        forward_nega,
        inverse,
        inverse_nega,
        pointwise,
        square
    )
}

/// [`super::radix::garner_two_portable`] compiled for AVX2.
///
/// # Safety
///
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn garner_two_avx2(r1: &mut [i32], r2: &mut [i32]) {
    super::radix::garner_two_portable(r1, r2);
}

/// All portable kernels compiled for AVX2, when this CPU has AVX2.
pub(super) fn kernels() -> Option<super::Kernels> {
    if !crate::cpu::avx2() {
        return None;
    }
    #[target_feature(enable = "avx2")]
    fn tf_forward(a: &mut [i32], p: Prime, tw: &Twiddles) {
        forward(a, p, tw)
    }
    #[target_feature(enable = "avx2")]
    fn tf_forward_nega(a: &mut [i32], p: Prime, tw: &Twiddles) {
        forward_nega(a, p, tw)
    }
    #[target_feature(enable = "avx2")]
    fn tf_inverse(a: &mut [i32], p: Prime, tw: &Twiddles) {
        inverse(a, p, tw)
    }
    #[target_feature(enable = "avx2")]
    fn tf_inverse_nega(a: &mut [i32], p: Prime, tw: &Twiddles) {
        inverse_nega(a, p, tw)
    }
    #[target_feature(enable = "avx2")]
    fn tf_pointwise(a: &mut [i32], b: &[i32], p: Prime) {
        pointwise(a, b, p)
    }
    #[target_feature(enable = "avx2")]
    fn tf_square(a: &mut [i32], p: Prime) {
        square(a, p)
    }
    Some(aux_kernels!(
        "avx2",
        // SAFETY: the AVX2 check above succeeded.
        |a, p, t| unsafe { tf_forward(a, p, t) },
        // SAFETY: the AVX2 check above succeeded.
        |a, p, t| unsafe { tf_forward_nega(a, p, t) },
        // SAFETY: the AVX2 check above succeeded.
        |a, p, t| unsafe { tf_inverse(a, p, t) },
        // SAFETY: the AVX2 check above succeeded.
        |a, p, t| unsafe { tf_inverse_nega(a, p, t) },
        // SAFETY: the AVX2 check above succeeded.
        |a, b, p| unsafe { tf_pointwise(a, b, p) },
        // SAFETY: the AVX2 check above succeeded.
        |a, p| unsafe { tf_square(a, p) }
    ))
}
