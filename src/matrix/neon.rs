//! NEON kernels. Same contracts as `portable.rs`.

use core::arch::aarch64::*;

pub(super) use crate::parse_simd::parse;

/// See `portable::panel`.
pub(super) fn panel(acc: &mut [u64], words: &[u32], d: &[u32; 8]) {
    let nb = acc.len() / 4;
    assert!(acc.len() == 4 * nb && words.len() == 32 * nb);
    // SAFETY: NEON is enabled at compile time. Block `b < nb` reads and writes
    // `acc[4 b..4 b + 4]` and reads `words[32 b..32 b + 32]`: in bounds by the assert.
    unsafe {
        let d0 = vld1q_u32(d.as_ptr());
        let d1 = vld1q_u32(d.as_ptr().add(4));
        macro_rules! row {
            ($a0:ident, $a1:ident, $t:expr, $d:expr, $lane:literal) => {{
                let t = vld1q_u32($t);
                $a0 = vmlal_laneq_u32::<$lane>($a0, vget_low_u32(t), $d);
                $a1 = vmlal_high_laneq_u32::<$lane>($a1, t, $d);
            }};
        }
        for b in 0..nb {
            let a = acc.as_mut_ptr().add(4 * b);
            let t = words.as_ptr().add(32 * b);
            let mut a0 = vld1q_u64(a);
            let mut a1 = vld1q_u64(a.add(2));
            row!(a0, a1, t, d0, 0);
            row!(a0, a1, t.add(4), d0, 1);
            row!(a0, a1, t.add(8), d0, 2);
            row!(a0, a1, t.add(12), d0, 3);
            row!(a0, a1, t.add(16), d1, 0);
            row!(a0, a1, t.add(20), d1, 1);
            row!(a0, a1, t.add(24), d1, 2);
            row!(a0, a1, t.add(28), d1, 3);
            vst1q_u64(a, a0);
            vst1q_u64(a.add(2), a1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_matches_portable() {
        super::super::tests::check_parse_matches_portable(parse);
    }

    #[test]
    fn panel_matches_portable() {
        super::super::tests::check_panel_matches_portable(panel);
    }
}
