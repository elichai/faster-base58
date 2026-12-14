//! Linked release consumer. The public repeat count amortizes timer overhead.
use core::hint::black_box;
use faster_base58::ct;
macro_rules! probe {
    ($name:ident,$size:literal,$f:ident) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(x: &[u8; $size], n: usize) {
            for _ in 0..n {
                let _ = black_box(ct::$f(black_box(x)));
            }
        }
    };
}
probe!(decode32, 44, decode_32);
probe!(decode64, 88, decode_64);
probe!(encode32, 32, encode_32);
probe!(encode64, 64, encode_64);

// Used by Memcheck as well as by the assembly inventory. Never expose
// the length, inspect a Choice or unwrap an invalid CtOption here.
#[unsafe(no_mangle)]
pub extern "C" fn padded(x: &[u8; 88], n: usize) {
    for _ in 0..n {
        let x = black_box(x);
        let _ = black_box(ct::decode_64_padded(x, x[0]));
        let _ = black_box(ct::decode_32_padded(x.first_chunk().unwrap(), x[1]));
        black_box(ct::encode_32_canonical(x.first_chunk().unwrap()));
        black_box(ct::encode_64_canonical(x.first_chunk().unwrap()));
    }
}
