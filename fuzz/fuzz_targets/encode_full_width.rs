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
    // - bits 0..5: encoder index among O(n log n) encoders eligible at 256 KiB / 1 MiB
    //   (`auto`, `ntt`, `ntt-cached`, `radix`, `radix-portable`, `ntt-portable`, `malachite`)
    // - bit 5: prepend 1,024 leading zero bytes (keeping full significant width)
    // - bit 6: nonperiodic SplitMix64 vs periodic payload repetition
    // - bit 7: 1 MiB (owned log19 twiddles) vs 256 KiB (cached twiddles, above IFMA NTT cutoffs)
    let (control, payload) = full_width::split_control(raw);
    let width = if control & 0x80 != 0 {
        1 << 20
    } else {
        1 << 18
    };
    let (_, input) = full_width::encode_input(raw, width, 0x20);
    let want = support::reference::encode(&input);
    assert!(
        support::residue::matches(&input, &want),
        "residue encode oracle"
    );
    let selector = support::scalar::selector(payload);
    let sig_bytes = support::significant_bytes(&input);
    let encoders: Vec<_> = support::ENCODERS
        .iter()
        .filter(|backend| backend.supports_fuzz(sig_bytes))
        .collect();
    let encoder = encoders[usize::from(control & 0x1F) % encoders.len()];
    // Always convert; short-only mutations must not avoid the multiplication/division trees.
    support::fuzz_encoder(encoder.name, encoder.run, &input, &want, selector, 7);
});
