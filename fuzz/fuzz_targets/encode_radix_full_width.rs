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
    // - bits 0..5: encoder index (`auto`, `radix`, `radix-portable`)
    // - bit 5: prepend 1,024 leading zero bytes (keeping full significant width)
    // - bit 6: nonperiodic SplitMix64 vs periodic payload repetition
    // - bit 7: 1 MiB (owned log19 twiddles) vs 256 KiB (cached twiddles)
    let (control, payload) = full_width::split_control(raw);
    let width = if control & 0x80 != 0 {
        1 << 20
    } else {
        1 << 18
    };
    let (_, input) = full_width::encode_input(raw, width, 0x20);
    let want = support::reference::encode(&input);
    let selector = support::scalar::selector(payload);
    let encoders = [
        (
            "auto",
            (|input, output| {
                faster_base58::Base58::bitcoin()
                    .encode(input)
                    .onto(output)
                    .map(str::len)
            }) as support::Encode,
        ),
        ("radix", faster_base58::internals::encode_radix),
        (
            "radix-portable",
            faster_base58::internals::encode_radix_portable,
        ),
    ];
    let (name, encode) = encoders[usize::from(control & 0x1F) % encoders.len()];
    // Always convert; short-only mutations must not avoid the multiplication tree.
    support::fuzz_encoder(name, encode, &input, &want, selector, 7);
});
