#![no_main]

#[path = "../full_width.rs"]
mod full_width;
#[path = "../../tests/support/mod.rs"]
mod support;

use libfuzzer_sys::fuzz_target;
#[path = "../isa.rs"]
mod isa;

fuzz_target!(init: isa::init(), |raw: &[u8]| {
    // Control byte (`raw[0]`):
    // - bits 0..3: encoder index among eligible full-width encoders
    // - bits 3..6: decoder index among eligible full-width decoders
    // - bit 6: nonperiodic SplitMix64 vs periodic payload repetition
    // - bit 7: prepend 1,024 leading zero bytes (keeping 65,537 significant bytes)
    let (control, input) = full_width::encode_input(raw, full_width::WIDTH, 0x80);
    let (_, payload) = full_width::split_control(raw);
    let selector = support::scalar::selector(payload);
    let want = support::oracle_encode(&input);

    let sig_bytes = support::significant_bytes(&input);
    let encoders: Vec<_> = support::ENCODERS
        .iter()
        .filter(|backend| backend.supports_fuzz(sig_bytes))
        .collect();
    let encoder = encoders[usize::from(control & 0x07) % encoders.len()];
    support::fuzz_encoder(encoder.name, encoder.run, &input, &want, selector, 7);

    let text = core::str::from_utf8(&want).unwrap();
    let sig_chars = support::significant_chars(&want);
    let decoders: Vec<_> = support::DECODERS
        .iter()
        .filter(|backend| backend.supports_fuzz(sig_chars))
        .collect();
    let decoder = decoders[usize::from((control >> 3) & 0x07) % decoders.len()];
    support::fuzz_decoder(decoder.name, decoder.run, text, &Ok(input), selector, 7);
});
