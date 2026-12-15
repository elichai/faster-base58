//! Smoke timing harness, not a substitute for dudect or physical target audit.
//! Run release on an isolated core; samples per class are configurable.
use faster_base58::{Base58, ct};
use std::hint::black_box;
use std::time::Instant;

fn ct() -> ct::ConstantTime {
    Base58::bitcoin().constant_time().unwrap()
}

#[unsafe(no_mangle)]
#[inline(never)]
pub fn audit_encode_32(input: &[u8; 32]) -> [u8; 44] {
    ct().encode(input).padded()
}

#[unsafe(no_mangle)]
#[inline(never)]
pub fn audit_encode_64(input: &[u8; 64]) -> [u8; 88] {
    ct().encode(input).padded()
}

#[unsafe(no_mangle)]
#[inline(never)]
pub fn audit_decode_32(input: &[u8; 44]) -> ct::CtOption<[u8; 32]> {
    ct().decode::<32>(input).padded()
}

#[unsafe(no_mangle)]
#[inline(never)]
pub fn audit_decode_64(input: &[u8; 88]) -> ct::CtOption<[u8; 64]> {
    ct().decode::<64>(input).padded()
}

#[derive(Clone, Copy, Default)]
struct Stats {
    n: u64,
    mean: f64,
    m2: f64,
}

impl Stats {
    fn push(&mut self, sample: f64) {
        self.n += 1;
        let delta = sample - self.mean;
        self.mean += delta / self.n as f64;
        self.m2 += delta * (sample - self.mean);
    }

    fn variance_of_mean(self) -> f64 {
        self.m2 / (self.n - 1) as f64 / self.n as f64
    }
}

// Public reproducible PRNG; not used to generate actual secrets.
fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn random<const N: usize>(state: &mut u64) -> [u8; N] {
    core::array::from_fn(|_| next(state) as u8)
}

fn measure<const N: usize, T>(
    name: &str,
    pairs: usize,
    mut make: impl FnMut(&mut u64) -> [[u8; N]; 2],
    convert: impl Fn(&[u8; N]) -> T,
) {
    let mut state = 0x9123_4567_89ab_cdef;
    // Warm dispatch, allocator/clock machinery and code before measurement.
    for _ in 0..1000 {
        for input in make(&mut state) {
            let _ = black_box(convert(black_box(&input)));
        }
    }
    let mut stats = [Stats::default(); 2];
    for _ in 0..pairs {
        let inputs = make(&mut state);
        let order = (next(&mut state) & 1) as usize;
        for class in [order, order ^ 1] {
            // Public class selection and pointer calculation precede timing.
            // Copy both classes into the same stack location to reduce
            // class-correlated memory-address effects.
            let input = black_box(inputs[class]);
            let start = Instant::now();
            let result = black_box(convert(black_box(&input)));
            let elapsed = start.elapsed();
            let _ = black_box(result);
            stats[class].push(elapsed.as_secs_f64() * 1e9);
        }
    }
    let [a, b] = stats;
    let t = (a.mean - b.mean) / (a.variance_of_mean() + b.variance_of_mean()).sqrt();
    println!(
        "{name}: n/class={} mean_a={:.2}ns mean_b={:.2}ns Welch t={t:.2}",
        a.n, a.mean, b.mean
    );
}

fn main() {
    let pairs = std::env::args()
        .nth(1)
        .map(|n| n.parse::<usize>().expect("sample count"))
        .unwrap_or(100_000);
    assert!(pairs >= 2);
    measure(
        "encode32 zero/random",
        pairs,
        |s| [[0; 32], random(s)],
        audit_encode_32,
    );
    measure(
        "encode64 zero/random",
        pairs,
        |s| [[0; 64], random(s)],
        audit_encode_64,
    );
    measure(
        "decode32 invalid first/last",
        pairs,
        |s| {
            let mut a = ct().encode(&random::<32>(s)).padded();
            let mut b = a;
            a[0] = b'0';
            b[43] = b'0';
            [a, b]
        },
        audit_decode_32,
    );
    measure(
        "decode32 valid/overflow",
        pairs,
        |s| [ct().encode(&random::<32>(s)).padded(), [b'z'; 44]],
        audit_decode_32,
    );
    measure(
        "decode64 valid/overflow",
        pairs,
        |s| [ct().encode(&random::<64>(s)).padded(), [b'z'; 88]],
        audit_decode_64,
    );
    measure(
        "decode32 valid/invalid",
        pairs,
        |s| {
            let a = ct().encode(&random::<32>(s)).padded();
            let mut b = a;
            b[0] = b'0';
            [a, b]
        },
        audit_decode_32,
    );
    measure(
        "decode64 invalid first/last",
        pairs,
        |s| {
            let mut a = ct().encode(&random::<64>(s)).padded();
            let mut b = a;
            a[0] = b'0';
            b[87] = b'0';
            [a, b]
        },
        audit_decode_64,
    );
    measure(
        "positive control: canonical encode64 zero/random",
        pairs,
        |s| [[0; 64], random(s)],
        |input| {
            let mut out = [0; 88];
            let len = faster_base58::Base58::bitcoin()
                .encode(input)
                .onto(&mut out)
                .expect("88 bytes suffice")
                .len();
            (out, len)
        },
    );
    println!("A small |t| does not prove constant-time behavior.");
}
