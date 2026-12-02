#![no_main]

#[path = "../full_width.rs"]
mod full_width;
#[path = "../../tests/support/mod.rs"]
mod support;

use libfuzzer_sys::fuzz_target;
#[path = "../isa.rs"]
mod isa;

fuzz_target!(init: isa::init(), |raw: &[u8]| {
    let (control, mut text) = full_width::decode_input(raw);
    let (_, payload) = full_width::split_control(raw);
    let selector = support::scalar::selector(payload);
    let want = support::oracle_decode_bytes(&text);
    // Domain filtering automatically keeps only the O(n log n) decoders at 128 KiB / 2 MiB.
    let sig = support::significant_chars(&text);
    let decoders: Vec<_> = support::DECODERS
        .iter()
        .filter(|backend| backend.supports_fuzz(sig))
        .collect();
    let backend = decoders[usize::from(control & 0x1F) % decoders.len()];
    support::fuzz_decoder(
        backend.name,
        backend.run,
        core::str::from_utf8(&text).unwrap(),
        &want,
        selector,
        15,
    );

    let at = selector % text.len();
    text[at] = [0, b'0', 0x80, 0xFF][selector % 4];
    support::fuzz_decoder(
        "public-invalid-bytes",
        |input: &[u8], output: &mut [u8]| {
            faster_base58::Base58::bitcoin()
                .decode(input)
                .onto(output)
                .map(|bytes| bytes.len())
        },
        &text[..],
        &Err(at),
        selector,
        15,
    );
});
