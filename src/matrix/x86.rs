//! `x86_64` kernels, picked at run time: AVX2 or opt-in VBMI parsing, AVX2 or SSE4.1 panels. Same
//! contracts as `portable.rs`.

use core::arch::x86_64::*;

use super::portable;

/// See `portable::parse`. With AVX2 it writes all `8 * digits.len().div_ceil(32)` groups.
pub(super) fn parse(digits: &[u8], groups: &mut [u32]) -> bool {
    assert!(groups.len() >= 8 * digits.len().div_ceil(32));
    if cfg!(vbmi_decode) && crate::cpu::vbmi() {
        // SAFETY: the existing VBMI check includes AVX-512F and BW.
        unsafe { crate::parse_vbmi::parse(digits, groups) }
    } else if crate::cpu::avx2() {
        // SAFETY: the CPU has AVX2.
        unsafe { crate::parse_x86::parse_avx2(digits, groups) }
    } else {
        portable::parse(digits, groups)
    }
}

/// See `portable::panel`.
pub(super) fn panel(acc: &mut [u64], words: &[u32], d: &[u32; 8]) {
    assert!(acc.len().is_multiple_of(4) && words.len() == 8 * acc.len());
    if crate::cpu::avx2() {
        // SAFETY: the CPU has AVX2.
        unsafe { avx2(acc, words, d) }
    } else if crate::cpu::sse41() {
        // SAFETY: the CPU has SSE4.1.
        unsafe { sse41(acc, words, d) }
    } else {
        portable::panel(acc, words, d)
    }
}

/// `super::convert` with [`avx2`] panels.
#[target_feature(enable = "avx2")]
pub(super) fn convert_avx2<'a>(
    parse: fn(&[u8], &mut [u32]) -> bool,
    digits: &[u8],
    scratch: &'a mut super::Scratch,
) -> Option<&'a [u64]> {
    super::convert_with(parse, |a, w, d| avx2(a, w, d), digits, scratch)
}

/// [`panel`] with AVX2, without its length check.
#[target_feature(enable = "avx2")]
pub(crate) fn avx2(acc: &mut [u64], words: &[u32], d: &[u32; 8]) {
    for (a, t) in acc
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(words.as_chunks::<32>().0)
    {
        let a = a.as_mut_ptr().cast::<__m256i>();
        let t = t.as_ptr().cast::<__m128i>();
        // SAFETY: `a` points to 32 bytes and `t` to 8 rows of 16 bytes; all accesses are
        // unaligned.
        unsafe {
            let mut s = _mm256_loadu_si256(a);
            for (r, &dr) in d.iter().enumerate() {
                // 4 words zero-extended to u64 lanes, times the group (`vpmuludq` uses the
                // low 32 bits of each lane).
                let w = _mm256_cvtepu32_epi64(_mm_loadu_si128(t.add(r)));
                s = _mm256_add_epi64(s, _mm256_mul_epu32(w, _mm256_set1_epi64x(dr as i64)));
            }
            _mm256_storeu_si256(a, s);
        }
    }
}

/// [`panel`] with SSE4.1, without its length check.
#[target_feature(enable = "sse4.1")]
fn sse41(acc: &mut [u64], words: &[u32], d: &[u32; 8]) {
    for (a, t) in acc
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(words.as_chunks::<32>().0)
    {
        let a = a.as_mut_ptr().cast::<__m128i>();
        let t = t.as_ptr().cast::<__m128i>();
        // SAFETY: as in `avx2`.
        unsafe {
            let mut a0 = _mm_loadu_si128(a);
            let mut a1 = _mm_loadu_si128(a.add(1));
            for (r, &dr) in d.iter().enumerate() {
                let w = _mm_loadu_si128(t.add(r));
                let dr = _mm_set1_epi64x(dr as i64);
                a0 = _mm_add_epi64(a0, _mm_mul_epu32(_mm_cvtepu32_epi64(w), dr));
                let hi = _mm_cvtepu32_epi64(_mm_srli_si128::<8>(w));
                a1 = _mm_add_epi64(a1, _mm_mul_epu32(hi, dr));
            }
            _mm_storeu_si128(a, a0);
            _mm_storeu_si128(a.add(1), a1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::DIGITS;
    use crate::tests::random_string;
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    /// `parse` against the portable kernel: the flag, and the groups when valid.
    fn check_parse(s: &[u8]) -> bool {
        let len = 8 * s.len().div_ceil(32);
        let (mut a, mut b) = (vec![0; len], vec![0; len]);
        let ok = portable::parse(s, &mut b);
        assert_eq!(parse(s, &mut a), ok, "{s:?}");
        if ok {
            assert_eq!(a, b, "{s:?}");
        }
        ok
    }

    #[test]
    fn vbmi_matches_portable() {
        if !crate::cpu::vbmi() {
            eprintln!("no AVX-512 VBMI on this CPU");
            return;
        }
        let check = |s: &[u8]| {
            let len = 8 * s.len().div_ceil(32);
            let mut expected = vec![0; len];
            let mut out = vec![u32::MAX; len + 2];
            let ok = portable::parse(s, &mut expected);
            // SAFETY: VBMI, BW and F were detected above.
            let got = unsafe { crate::parse_vbmi::parse(s, &mut out[1..=len]) };
            assert_eq!(got, ok);
            assert_eq!((out[0], out[len + 1]), (u32::MAX, u32::MAX));
            if ok {
                assert_eq!(&out[1..=len], &expected);
            }
        };
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(58);
        for n in [
            0, 1, 31, 32, 33, 40, 44, 63, 64, 65, 88, 96, 97, 127, 128, 129,
        ] {
            check(random_string(&mut rng, n).as_bytes());
        }
        for c in 0..=255u8 {
            let mut text = [b'z'; 88];
            // Exercise both the masked store and the full block. High-bit
            // aliases of valid ASCII must still fail.
            for i in [0, 23, 24, 87] {
                text[i] = c;
                check(&text);
                text[i] = b'z';
            }
        }
    }

    #[test]
    fn parse_matches_portable() {
        if !crate::cpu::avx2() {
            eprintln!("no AVX2 on this CPU: AVX2 parse not run");
        }
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(10);
        let lens: &[usize] = if cfg!(miri) {
            &[1, 31, 32, 33, 65]
        } else {
            &[255, 256, 257, 1000, 5632]
        };
        for n in (0..=if cfg!(miri) { 0 } else { 100 }).chain(lens.iter().copied()) {
            let valid = random_string(&mut rng, n);
            assert!(check_parse(valid.as_bytes()));
            assert!(check_parse("z".repeat(n).as_bytes()));
            if n > 0 {
                let pos = rng.next_u32() as usize % n;
                assert!(!check_parse(
                    format!("{}0{}", &valid[..pos], &valid[pos + 1..]).as_bytes()
                ));
            }
        }
    }

    /// Every byte value at every position of a full block and a padded head.
    #[test]
    fn parse_flags_every_byte() {
        for n in [31, 32, 33, 64] {
            for pos in 0..n {
                for c in 0..=255u8 {
                    let mut s = vec![b'z'; n];
                    s[pos] = c;
                    assert_eq!(check_parse(&s), DIGITS[c as usize] < 58, "{c} at {pos}");
                }
            }
        }
    }

    /// Each kernel this CPU has against the portable one.
    #[test]
    fn kernels_match_portable() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(9);
        for nb in [0, 1, 2, 7, 50] {
            let acc: Vec<u64> = (0..4 * nb).map(|_| rng.next_u64() >> 24).collect();
            let words: Vec<u32> = (0..32 * nb).map(|_| rng.next_u32()).collect();
            let d: [u32; 8] = core::array::from_fn(|_| rng.next_u32() % 58u32.pow(4));
            let mut want = acc.clone();
            portable::panel(&mut want, &words, &d);
            let mut got = acc.clone();
            panel(&mut got, &words, &d);
            assert_eq!(got, want, "dispatch, nb {nb}");
            if crate::cpu::sse41() {
                let mut got = acc.clone();
                // SAFETY: the CPU has SSE4.1.
                unsafe { sse41(&mut got, &words, &d) };
                assert_eq!(got, want, "sse4.1, nb {nb}");
            }
            if crate::cpu::avx2() {
                let mut got = acc.clone();
                // SAFETY: the CPU has AVX2.
                unsafe { avx2(&mut got, &words, &d) };
                assert_eq!(got, want, "avx2, nb {nb}");
            } else {
                eprintln!("no AVX2 on this CPU: AVX2 kernel not run");
            }
        }
    }
}
