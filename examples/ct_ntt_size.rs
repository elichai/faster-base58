//! Link-size fixture: same dimensions, dependencies and inputs in all modes.
//! CT_SIZE_MODE=fast/fixed/both at compile time; the both-mode choice is public.
//! Only the NTT multiplication paths are exercised, not whole Base58 APIs.
use faster_base58::internals::{RadixCarryBench, WrappedCarryBench};
use std::hint::black_box;

fn run<const CT: bool>(seed: u64) {
    let a = vec![seed; 512];
    let b = vec![seed.rotate_left(17); 512];
    let mut out = vec![0; 256];
    WrappedCarryBench::new(256, false).run::<CT>(
        black_box(&mut out),
        black_box(&a),
        black_box(&b),
    );
    let _ = black_box(out);

    let a = vec![(seed % 58u64.pow(5)) as u32; 128];
    let b = vec![(seed.rotate_left(17) % 58u64.pow(5)) as u32; 128];
    let mut out = vec![0; 256];
    RadixCarryBench::new(256, false).run::<CT>(
        black_box(&mut out),
        black_box(&a),
        black_box(&b),
    );
    let _ = black_box(out);
}

fn main() {
    let seed = black_box(42u64);
    match option_env!("CT_SIZE_MODE").unwrap_or("both") {
        "fast" => run::<false>(seed),
        "fixed" => run::<true>(seed),
        "both" => {
            // Both APIs reachable in one binary; no secret selects the policy.
            run::<false>(seed);
            run::<true>(seed);
        }
        _ => panic!("expected CT_SIZE_MODE=fast, fixed or both"),
    }
}
