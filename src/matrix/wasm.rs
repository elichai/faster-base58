//! Wasm SIMD128 kernels. Same contracts as `portable.rs`.

use core::arch::wasm32::*;

pub(super) use crate::parse_simd::parse;

/// See `portable::panel`.
pub(super) fn panel(acc: &mut [u64], words: &[u32], d: &[u32; 8]) {
    let nb = acc.len() / 4;
    assert!(acc.len() == 4 * nb && words.len() == 32 * nb);
    let splats = d.map(|d| u32x4_splat(d));
    for b in 0..nb {
        // From memory: LLVM would otherwise hoist the splats' zero extension out of the
        // loop, and the products become `i64x2.mul`, which V8 expands to about seven
        // instructions on `AArch64`.
        let d = *core::hint::black_box(&splats);
        // SAFETY: block `b < nb` reads and writes `acc[4 b..4 b + 4]` and reads
        // `words[32 b..32 b + 32]`: in bounds by the assert.
        unsafe {
            let a = acc.as_mut_ptr().add(4 * b);
            let t = words.as_ptr().add(32 * b);
            let mut a0 = v128_load(a.cast());
            let mut a1 = v128_load(a.add(2).cast());
            for (r, &d) in d.iter().enumerate() {
                let w = v128_load(t.add(4 * r).cast());
                a0 = i64x2_add(a0, u64x2_extmul_low_u32x4(w, d));
                a1 = i64x2_add(a1, u64x2_extmul_high_u32x4(w, d));
            }
            v128_store(a.cast(), a0);
            v128_store(a.add(2).cast(), a1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::portable;
    use super::*;
    use crate::common::DIGITS;

    #[test]
    fn parse_matches_portable() {
        super::super::tests::check_parse_matches_portable(parse);
    }

    /// Every byte value at every position of a block, against the scalar flag.
    #[test]
    fn parse_flags_every_byte() {
        for c in 0..=255u8 {
            for pos in 0..17 {
                let mut s = vec![b'z'; 17];
                s[pos] = c;
                let mut g = vec![0; 8];
                let ok = parse(&s, &mut g);
                assert_eq!(ok, DIGITS[c as usize] < 58, "byte {c} at {pos}");
                if ok {
                    let mut want = vec![0; 8];
                    assert!(portable::parse(&s, &mut want));
                    assert_eq!(g, want, "byte {c} at {pos}");
                }
            }
        }
    }

    #[test]
    fn panel_matches_portable() {
        super::super::tests::check_panel_matches_portable(panel);
    }
}
