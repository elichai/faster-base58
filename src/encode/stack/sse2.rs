//! Two-lane rolling products for x86-64 CPUs without AVX2.

use core::arch::x86_64::*;

pub(super) fn stripe<const ADD: bool>(out: &mut [u64], a: &[u32], b: &[u32]) {
    assert!(!b.is_empty() && b.len() <= 22 && out.len() == a.len() + b.len());
    // PMULUDQ multiplies the low 32 bits of each 64-bit lane.
    let mut padded = [0u64; 26];
    for (dst, &v) in padded[2..].iter_mut().zip(b) {
        *dst = u64::from(v);
    }
    // SAFETY: The module requires SSE2. Each load from padded starts at
    // 2 + 2*u - r in 1..=24, with room for two u64s. Each group writes
    // a pair and may read the same pair. Its end is at most a.len()
    // rounded up to even, within out because b is nonempty.
    unsafe {
        let zero = _mm_setzero_si128();
        let mut sums = [zero; 12];
        for (g, group) in a.chunks(2).enumerate() {
            // Lane s accumulates a[2*g+r] * b[2*u+s-r]. After the two
            // rows no later input can contribute to sums[0].
            for (r, &v) in group.iter().enumerate() {
                let av = _mm_set1_epi32(v as i32);
                for (u, sum) in sums.iter_mut().enumerate() {
                    let bv = _mm_loadu_si128(padded.as_ptr().add(2 + 2 * u - r).cast());
                    *sum = _mm_add_epi64(*sum, _mm_mul_epu32(av, bv));
                }
            }
            let ptr = out.as_mut_ptr().add(2 * g).cast();
            let v = if ADD {
                _mm_add_epi64(sums[0], _mm_loadu_si128(ptr))
            } else {
                sums[0]
            };
            _mm_storeu_si128(ptr, v);
            sums = core::array::from_fn(|i| if i < 11 { sums[i + 1] } else { zero });
        }
        // The arrays have identical size and allow all bit patterns.
        // Only the final b.len() or b.len()-1 coefficients remain.
        let values: [u64; 24] = core::mem::transmute(sums);
        let rem = &mut out[a.len().next_multiple_of(2)..];
        rem.copy_from_slice(&values[..rem.len()]);
    }
}
