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
    support::fuzz_decoder(backend.name, backend.run, &text, &want, selector, 15);

    // Keep invalid offset, invalid byte, and capacity sampling on independent bits so
    // every invalid byte occurs at all SIMD lane alignments and with short buffers.
    let at = selector.rotate_right(5) % text.len();
    text[at] = [0, b'0', 0x80, 0xFF][(selector >> 21) & 3];
    support::fuzz_decoder(
        backend.name,
        backend.run,
        &text,
        &Err(at),
        selector.rotate_right(11),
        15,
    );
});
