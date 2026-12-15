//! Same-binary fixed-work arithmetic comparison. No allocation or NTT table
//! construction in the timed region. A/A measures benchmark noise.
use std::{hint::black_box, time::Instant};

use faster_base58::internals::{
    RadixCarryBench, WrappedCarryBench, add_carry_bench, radix_carry_bench,
};

fn median(x: &mut [f64]) -> f64 {
    x.sort_by(f64::total_cmp);
    x[x.len() / 2]
}

fn compare(mut run: impl FnMut(usize), name: &str, n: usize) {
    compare_batches(
        |arm, count| {
            let start = Instant::now();
            for _ in 0..count {
                run(arm);
            }
            start.elapsed().as_nanos()
        },
        name,
        n,
    );
}

// Return elapsed ns for count calls. A destructive kernel can restore its
// inputs between timed batches, without charging either policy for the copy.
fn compare_batches(mut elapsed: impl FnMut(usize, usize) -> u128, name: &str, n: usize) {
    const ROUNDS: usize = 9;
    const BLOCK_NS: u128 = 5_000_000;
    let mut samples = [[0.0; ROUNDS]; 3];
    let mut iters = [0; 3];
    for (i, it) in iters.iter_mut().enumerate() {
        elapsed(i, 1);
        *it = (8 * BLOCK_NS / elapsed(i, 8).max(1)).clamp(1, 1_000_000) as usize;
    }
    for (r, first) in (0..3).cycle().take(ROUNDS).enumerate() {
        for k in 0..3 {
            let i = (first + k) % 3;
            samples[i][r] = elapsed(i, iters[i]) as f64 / iters[i] as f64;
        }
    }
    let mut ct = core::array::from_fn::<_, ROUNDS, _>(|i| samples[1][i] / samples[0][i]);
    let mut aa = core::array::from_fn::<_, ROUNDS, _>(|i| samples[2][i] / samples[0][i]);
    let ct_ratio = median(&mut ct);
    let aa_ratio = median(&mut aa);
    println!(
        "| {name} | {n} | {:.1} | {:.1} | {ct_ratio:.3} | {:.3}–{:.3} | {aa_ratio:.3} |",
        median(&mut samples[0]),
        median(&mut samples[1]),
        ct[0],
        ct[ROUNDS - 1],
    );
}

fn main() {
    println!(
        "| case | limbs or digits | original ns | fixed-work ns | CT/original | range | A/A |"
    );
    println!("|---|---:|---:|---:|---:|---|---:|");
    for n in [4, 16, 64, 256, 1024, 4096, 16384, 65536] {
        // Adding zero leaves the operand unchanged, so no timed reset. The
        // old routine stops immediately; the fixed-work path scans the tail.
        let mut a = vec![0x1234_5678_9abc_def0; n];
        compare(
            |arm| {
                let a = black_box(&mut a[..]);
                let b = black_box(&[0]);
                let _ = black_box(if arm == 1 {
                    add_carry_bench::<true>(a, b)
                } else {
                    add_carry_bench::<false>(a, b)
                });
            },
            "add zero",
            n,
        );
    }
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for n in [32, 128, 512, 2048, 8192, 32768] {
        for (name, width) in [("wrapped NTT", n), ("wrapped NTT + fold", 2 * n)] {
            let a: Vec<_> = (0..width).map(|_| random()).collect();
            let b: Vec<_> = (0..width).map(|_| random()).collect();
            let mut plan = WrappedCarryBench::new(n, false);
            let mut out = vec![0; n];
            plan.run::<false>(&mut out, &a, &b);
            let want = out.clone();
            plan.run::<true>(&mut out, &a, &b);
            assert_eq!(out, want);
            if width == n {
                // Reuse the exact Garner output from the complete product.
                let carry = |arm: usize, dst: &mut [u64]| {
                    if arm == 1 {
                        plan.carry_only::<true>(dst);
                    } else {
                        plan.carry_only::<false>(dst);
                    }
                    black_box(dst);
                };
                for arm in 0..2 {
                    out.fill(0);
                    carry(arm, &mut out);
                    assert_eq!(out, want);
                }
                compare(
                    |arm| carry(arm, black_box(&mut out)),
                    "wrapped CRT carry",
                    n,
                );
            }
            compare(
                |arm| {
                    let (out, a, b) = (
                        black_box(&mut out[..]),
                        black_box(&a[..]),
                        black_box(&b[..]),
                    );
                    if arm == 1 {
                        plan.run::<true>(out, a, b);
                    } else {
                        plan.run::<false>(out, a, b);
                    }
                },
                name,
                n,
            );
        }
    }
    const B: u64 = 58u64.pow(5);
    for n in [64, 256, 1024, 4096, 16384, 65536] {
        let mut coefficients: Vec<_> = (0..n)
            .map(|_| (random() % (B * B), random() % (B * B)))
            .collect();
        coefficients[n - 4..].fill((0, 0));
        let mut out = vec![0; n];
        radix_carry_bench::<false>(&mut out, &coefficients);
        let want = out.clone();
        radix_carry_bench::<true>(&mut out, &coefficients);
        assert_eq!(out, want);
        compare(
            |arm| {
                let (out, coef) = (black_box(&mut out[..]), black_box(&coefficients[..]));
                if arm == 1 {
                    radix_carry_bench::<true>(out, coef);
                } else {
                    radix_carry_bench::<false>(out, coef);
                }
            },
            "radix carry",
            n,
        );
        let a: Vec<_> = (0..n / 2).map(|_| (random() % B) as u32).collect();
        let b: Vec<_> = (0..n / 2).map(|_| (random() % B) as u32).collect();
        let mut plan = RadixCarryBench::new(n, false);
        plan.run::<false>(&mut out, &a, &b);
        let want = out.clone();
        plan.run::<true>(&mut out, &a, &b);
        assert_eq!(out, want);
        compare(
            |arm| {
                let (out, a, b) = (
                    black_box(&mut out[..]),
                    black_box(&a[..]),
                    black_box(&b[..]),
                );
                if arm == 1 {
                    plan.run::<true>(out, a, b);
                } else {
                    plan.run::<false>(out, a, b);
                }
            },
            "radix NTT",
            n,
        );

        let input = plan.prepare_finish(&a, &b).to_vec();
        let width = input.len();
        // Bound the workspace, amortize timer reads, and avoid timing the
        // reset. Reusing overwritten Garner output would change the product.
        let batch = (65536 / width).clamp(1, 64);
        let mut work = vec![0; batch * width];
        let mut finish = |arm: usize, planes: &mut [i32], dst: &mut [u32]| {
            if arm == 1 {
                plan.finish_only::<true>(planes, dst);
            } else {
                plan.finish_only::<false>(planes, dst);
            }
            black_box(dst);
        };
        for arm in 0..2 {
            out.fill(0);
            finish(arm, &mut input.clone(), &mut out);
            assert_eq!(out, want);
        }
        compare_batches(
            |arm, count| {
                let mut ns = 0;
                for start in (0..count).step_by(batch) {
                    let active = &mut work[..(count - start).min(batch) * width];
                    for r in active.chunks_exact_mut(width) {
                        r.copy_from_slice(&input);
                    }
                    let t = Instant::now();
                    for r in active.chunks_exact_mut(width) {
                        finish(arm, black_box(r), black_box(&mut out));
                    }
                    ns += t.elapsed().as_nanos();
                }
                ns
            },
            "radix finish",
            n,
        );
    }
}
