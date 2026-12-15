#![no_main]

use faster_base58::{Base58, ct};
use libfuzzer_sys::fuzz_target;
#[path = "../isa.rs"]
mod isa;

fn ct() -> ct::ConstantTime {
    Base58::bitcoin().constant_time().unwrap()
}

macro_rules! check {
    ($data:expr, $n:literal, $width:literal) => {{
        let data = $data;
        let mut input = [0; $n];
        let len = data.len().min($n);
        input[$n - len..].copy_from_slice(&data[..len]);
        let expected = bs58::encode(input).into_vec();
        let mut text = [b'1'; $width];
        text[$width - expected.len()..].copy_from_slice(&expected);
        assert_eq!(ct().encode(&input).padded(), text);
        assert_eq!(ct().encode(&input).canonical().expose_bytes(), expected);
        assert_eq!(ct().decode::<$n>(&text).padded().unwrap(), input);
        assert_eq!(ct().decode::<$n>(&expected).canonical().unwrap(), input);

        // Let the fuzzer mutate text and the claimed length independently.
        // Numeric fields discard padding, canonical strings preserve zero bytes.
        let raw = &data[..data.len().min($width)];
        let claimed = data.get($width).copied().unwrap_or(raw.len() as u8);
        let decoded = bs58::decode(raw).into_vec().ok();
        let canonical = decoded
            .as_deref()
            .and_then(|v| <[u8; $n]>::try_from(v).ok());
        assert_eq!(
            Option::<[u8; $n]>::from(ct().decode::<$n>(raw).canonical()),
            canonical
        );
        let numeric = decoded.and_then(|bytes| {
            let value = &bytes[bytes.iter().take_while(|&&b| b == 0).count()..];
            let mut result = [0; $n];
            let offset = ($n as usize).checked_sub(value.len())?;
            result[offset..].copy_from_slice(value);
            Some(result)
        });
        let mut field = [b'1'; $width];
        field[$width - raw.len()..].copy_from_slice(raw);
        assert_eq!(
            Option::<[u8; $n]>::from(ct().decode::<$n>(&field).padded()),
            numeric
        );
        let padded =
            numeric.filter(|bytes| bs58::encode(bytes).into_vec().len() == usize::from(claimed));
        assert_eq!(
            Option::<[u8; $n]>::from(ct().decode::<$n>(&field).padded_canonical(claimed)),
            padded
        );
    }};
}

fuzz_target!(init: isa::init(), |data: &[u8]| {
    check!(data, 32, 44);
    check!(data, 64, 88);
});
