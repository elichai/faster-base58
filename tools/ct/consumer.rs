//! Linked release consumer. The public repeat count amortizes timer overhead.
use core::hint::black_box;
use faster_base58::{Base58, ct};

fn ct() -> ct::ConstantTime {
    Base58::bitcoin().constant_time().unwrap()
}

macro_rules! probe {
    ($name:ident,$size:literal,$f:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(x: &[u8; $size], n: usize) {
            for _ in 0..n {
                let _ = black_box(($f)(black_box(x)));
            }
        }
    };
}
probe!(decode32, 44, |x: &[u8; 44]| ct().decode::<32>(x).padded());
probe!(decode64, 88, |x: &[u8; 88]| ct().decode::<64>(x).padded());
probe!(encode32, 32, |x: &[u8; 32]| ct().encode(x).padded());
probe!(encode64, 64, |x: &[u8; 64]| ct().encode(x).padded());

// Used by Memcheck as well as by the assembly inventory. Never expose
// the length, inspect a Choice or unwrap an invalid CtOption here.
#[unsafe(no_mangle)]
pub extern "C" fn padded(x: &[u8; 88], n: usize) {
    for _ in 0..n {
        let x = black_box(x);
        let _ = black_box(ct().decode::<64>(x).padded_canonical(x[0]));
        let _ = black_box(ct().decode::<32>(&x[..44]).padded_canonical(x[1]));
        black_box(ct().encode(x.first_chunk::<32>().unwrap()).canonical());
        black_box(ct().encode(x.first_chunk::<64>().unwrap()).canonical());
    }
}
