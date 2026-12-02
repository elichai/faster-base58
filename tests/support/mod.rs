#![allow(
    dead_code,
    reason = "Each test and benchmark uses a subset of these shared helpers"
)]

pub mod malachite;
pub mod reference;
pub mod residue;
pub mod scalar;

use faster_base58::{BufferTooSmall, Error};

pub const ALPHABET: &[u8; 58] = scalar::ALPHABET;
pub type Encode = fn(&[u8], &mut [u8]) -> Result<usize, BufferTooSmall>;
pub type Decode = fn(&str, &mut [u8]) -> Result<usize, Error>;

/// Longest input, in bytes or characters, for the quadratic `batched` and `no-alloc`
/// backends (`no-alloc` calls `batched` at these sizes). Their carry bounds hold per limb
/// whatever the length; `large_inputs_round_trip` and `large_inputs_match_batched` check
/// them at 200-300 K. Above this they took about half of the full-width replay time.
pub const QUADRATIC_MAX_LEN: usize = 8 * 1024 + 1;

/// Upper fuzz cap for standalone Karatsuba (`dc`), matching `encode_all` / `decode_all`.
/// Above this, $O(n^{1.585})$ conversions starve full-width mutation budgets without
/// reaching new thresholds beyond 64 KiB / 89.5 KiB.
pub const KARATSUBA_MAX_ENCODE_LEN: usize = 64 * 1024 + 1;
pub const KARATSUBA_MAX_DECODE_LEN: usize = 89_502;

fn zero() -> usize {
    0
}

fn encode_matrix_min() -> usize {
    faster_base58::internals::MATRIX_ENCODE_MIN_BYTES
}

fn decode_matrix_min() -> usize {
    faster_base58::internals::MATRIX_DECODE_MIN_CHARS
}

/// Conservative lower bound across the divide-and-conquer / NTT / Malachite encoders'
/// batched fallbacks (`DC_IFMA_THRESHOLD = 448`, `ENCODE_THRESHOLD = 3072`).
fn encode_dc_min() -> usize {
    if faster_base58::internals::ifma_threshold() != 0 {
        449
    } else {
        3073
    }
}

fn decode_dc_min() -> usize {
    faster_base58::internals::dc_decode_min_digits() + 1
}

pub struct EncodeBackend {
    pub name: &'static str,
    pub run: Encode,
    /// Minimum significant bytes for fuzz execution (skips redundant batched fallbacks).
    pub min: fn() -> usize,
    /// Maximum significant bytes for fuzz execution (algorithmic limit or cost cap).
    pub max: usize,
    /// Algorithmic maximum significant bytes supported by the backend.
    pub alg_max: usize,
}

impl EncodeBackend {
    pub fn supports_fuzz(&self, sig_len: usize) -> bool {
        (self.min)() <= sig_len && sig_len <= self.max
    }

    pub fn supports_test(&self, total_len: usize, sig_len: usize) -> bool {
        sig_len <= self.alg_max && !skip_quadratic(self.name, total_len)
    }
}

pub struct DecodeBackend {
    pub name: &'static str,
    pub run: Decode,
    /// Minimum significant characters for fuzz execution (skips redundant batched fallbacks).
    pub min: fn() -> usize,
    /// Maximum significant characters for fuzz execution (algorithmic limit or cost cap).
    pub max: usize,
    /// Algorithmic maximum significant characters supported by the backend.
    pub alg_max: usize,
}

impl DecodeBackend {
    pub fn supports_fuzz(&self, sig_len: usize) -> bool {
        (self.min)() <= sig_len && sig_len <= self.max
    }

    pub fn supports_test(&self, total_len: usize, sig_len: usize) -> bool {
        sig_len <= self.alg_max && !skip_quadratic(self.name, total_len)
    }
}

pub fn significant_bytes(data: &[u8]) -> usize {
    data.len() - data.iter().take_while(|&&byte| byte == 0).count()
}

pub fn significant_chars(input: &[u8]) -> usize {
    input.len() - input.iter().take_while(|&&byte| byte == b'1').count()
}

pub const ENCODERS: &[EncodeBackend] = &[
    EncodeBackend {
        name: "auto",
        run: |input, output| {
            faster_base58::Base58::bitcoin()
                .encode(input)
                .onto(output)
                .map(str::len)
        },
        min: zero,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "no-alloc",
        run: faster_base58::internals::encode_no_alloc,
        min: zero,
        max: QUADRATIC_MAX_LEN,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "batched",
        run: faster_base58::internals::encode_batched,
        min: zero,
        max: QUADRATIC_MAX_LEN,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "dc",
        run: faster_base58::internals::encode_karatsuba,
        min: encode_dc_min,
        max: KARATSUBA_MAX_ENCODE_LEN,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "ntt",
        run: faster_base58::internals::encode_ntt,
        min: encode_dc_min,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "ntt-cached",
        run: faster_base58::internals::encode_ntt_cached,
        min: encode_dc_min,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "radix",
        run: faster_base58::internals::encode_radix,
        min: zero,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "radix-portable",
        run: faster_base58::internals::encode_radix_portable,
        min: zero,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "ntt-portable",
        run: faster_base58::internals::encode_ntt_portable,
        min: encode_dc_min,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "malachite",
        run: malachite::encode_malachite,
        min: encode_dc_min,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    EncodeBackend {
        name: "matrix",
        run: faster_base58::internals::encode_matrix,
        min: encode_matrix_min,
        max: faster_base58::internals::MATRIX_ENCODE_MAX_BYTES,
        alg_max: faster_base58::internals::MATRIX_ENCODE_MAX_BYTES,
    },
    EncodeBackend {
        name: "matrix-portable",
        run: faster_base58::internals::encode_matrix_portable,
        min: encode_matrix_min,
        max: faster_base58::internals::MATRIX_ENCODE_MAX_BYTES,
        alg_max: faster_base58::internals::MATRIX_ENCODE_MAX_BYTES,
    },
];

pub const DECODERS: &[DecodeBackend] = &[
    DecodeBackend {
        name: "auto",
        run: |input, output| {
            faster_base58::Base58::bitcoin()
                .decode(input)
                .onto(output)
                .map(|bytes| bytes.len())
        },
        min: zero,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    DecodeBackend {
        name: "no-alloc",
        run: faster_base58::internals::decode_no_alloc,
        min: zero,
        max: QUADRATIC_MAX_LEN,
        alg_max: usize::MAX,
    },
    DecodeBackend {
        name: "batched",
        run: faster_base58::internals::decode_batched,
        min: zero,
        max: QUADRATIC_MAX_LEN,
        alg_max: usize::MAX,
    },
    DecodeBackend {
        name: "dc",
        run: faster_base58::internals::decode_karatsuba,
        min: decode_dc_min,
        max: KARATSUBA_MAX_DECODE_LEN,
        alg_max: usize::MAX,
    },
    DecodeBackend {
        name: "ntt",
        run: faster_base58::internals::decode_ntt,
        min: decode_dc_min,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    DecodeBackend {
        name: "ntt-cached",
        run: faster_base58::internals::decode_ntt_cached,
        min: decode_dc_min,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    DecodeBackend {
        name: "ntt-portable",
        run: faster_base58::internals::decode_ntt_portable,
        min: decode_dc_min,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    DecodeBackend {
        name: "malachite",
        run: malachite::decode_malachite,
        min: decode_dc_min,
        max: usize::MAX,
        alg_max: usize::MAX,
    },
    DecodeBackend {
        name: "matrix",
        run: faster_base58::internals::decode_matrix,
        min: decode_matrix_min,
        max: faster_base58::internals::MATRIX_DECODE_MAX_CHARS,
        alg_max: faster_base58::internals::MATRIX_DECODE_MAX_CHARS,
    },
    DecodeBackend {
        name: "matrix-portable",
        run: faster_base58::internals::decode_matrix_portable,
        min: decode_matrix_min,
        max: faster_base58::internals::MATRIX_DECODE_MAX_CHARS,
        alg_max: faster_base58::internals::MATRIX_DECODE_MAX_CHARS,
    },
];

const GUARD: usize = 16;
const CANARY: u8 = 0xA5;

/// Output capacities for a result of `n` bytes or characters: empty, one short, exact, with
/// slack, and one picked by `selector`. Large backends reject capacities below about
/// `n - 2` before converting, so one short, exact and slack each cost a whole conversion.
/// Above [`QUADRATIC_MAX_LEN`], exact and slack alternate by input.
fn capacities(n: usize, selector: usize) -> impl Iterator<Item = usize> {
    let skip = match (n > QUADRATIC_MAX_LEN, selector & 1) {
        (false, _) => None,
        (true, 0) => Some(n + 17),
        (true, _) => Some(n),
    };
    [0, n.saturating_sub(1), n, n + 17, selector % (n + 18)]
        .into_iter()
        .filter(move |&capacity| Some(capacity) != skip)
}

pub fn check_encoder(name: &str, encode: Encode, data: &[u8], want: &[u8], selector: usize) {
    let n = want.len();
    for capacity in capacities(n, selector) {
        check_encoder_capacity(name, encode, data, want, capacity);
    }
}

pub fn check_encoder_capacity(
    name: &str,
    encode: Encode,
    data: &[u8],
    want: &[u8],
    capacity: usize,
) {
    let n = want.len();
    let mut storage = vec![CANARY; GUARD + capacity + GUARD];
    let result = encode(data, &mut storage[GUARD..GUARD + capacity]);
    assert!(
        storage[..GUARD].iter().all(|&x| x == CANARY),
        "{name}: prefix canary"
    );
    assert!(
        storage[GUARD + capacity..].iter().all(|&x| x == CANARY),
        "{name}: suffix canary"
    );
    if capacity < n {
        assert_eq!(
            result,
            Err(BufferTooSmall),
            "{name}: {} bytes into {capacity}",
            data.len()
        );
    } else {
        assert_eq!(
            result,
            Ok(n),
            "{name}: {} bytes into {capacity}",
            data.len()
        );
        assert_eq!(&storage[GUARD..GUARD + n], want, "{name}: output");
        assert!(
            storage[GUARD + n..].iter().all(|&x| x == CANARY),
            "{name}: wrote past result"
        );
    }
}

fn skip_quadratic(name: &str, len: usize) -> bool {
    len > QUADRATIC_MAX_LEN && matches!(name, "batched" | "no-alloc")
}

/// Exact-sized output allocation (no in-buffer guard padding) so `ASan` heap redzones catch
/// 1-byte out-of-bounds reads as well as writes; slack bytes past `n` still check canaries.
pub fn fuzz_encoder_capacity(
    name: &str,
    encode: Encode,
    data: &[u8],
    want: &[u8],
    capacity: usize,
) {
    let n = want.len();
    let mut output = vec![CANARY; capacity];
    let result = encode(data, &mut output);
    if capacity < n {
        assert_eq!(
            result,
            Err(BufferTooSmall),
            "{name}: {} bytes into {capacity}",
            data.len()
        );
    } else {
        assert_eq!(
            result,
            Ok(n),
            "{name}: {} bytes into {capacity}",
            data.len()
        );
        assert_eq!(&output[..n], want, "{name}: output");
        assert!(
            output[n..].iter().all(|&x| x == CANARY),
            "{name}: wrote past result"
        );
    }
}

/// Exact-sized output allocation for fuzzing decoders; see [`fuzz_encoder_capacity`].
pub fn fuzz_decoder_capacity<T: AsRef<[u8]> + ?Sized>(
    name: &str,
    decode: impl Fn(&T, &mut [u8]) -> Result<usize, Error>,
    input: &T,
    want: &Result<Vec<u8>, usize>,
    capacity: usize,
) {
    let len = input.as_ref().len();
    let mut output = vec![CANARY; capacity];
    let result = decode(input, &mut output);
    match want {
        Ok(bytes) if capacity >= bytes.len() => {
            let n = bytes.len();
            assert_eq!(result, Ok(n), "{name}: {len} characters into {capacity}");
            assert_eq!(&output[..n], bytes, "{name}: output");
            assert!(
                output[n..].iter().all(|&x| x == CANARY),
                "{name}: wrote past result"
            );
        }
        Ok(_) => assert_eq!(result, Err(Error::BufferTooSmall), "{name}: short buffer"),
        Err(index) => {
            let index = *index;
            let invalid = Err(Error::InvalidCharacter { index });
            // Error precedence is unspecified when the buffer is also too small.
            assert!(
                result == invalid || (capacity < len && result == Err(Error::BufferTooSmall)),
                "{name}: {result:?}, expected invalid byte {index}, capacity {capacity}"
            );
        }
    }
}

/// One short capacity below `n > 0`: empty, one short, or a selector-chosen prefix.
pub fn short_capacity(n: usize, selector: usize) -> usize {
    debug_assert!(n > 0);
    match (selector >> 1) % 3 {
        0 => 0,
        1 => n - 1,
        _ => (selector >> 4) % n,
    }
}

/// One full fuzz conversion (exact or +17 slack), plus one sampled short-buffer check when
/// `selector & short_mask == 0`.
pub fn fuzz_encoder(
    name: &str,
    encode: Encode,
    data: &[u8],
    want: &[u8],
    selector: usize,
    short_mask: usize,
) {
    let n = want.len();
    fuzz_encoder_capacity(name, encode, data, want, n + (selector & 1) * 17);
    if n > 0 && selector & short_mask == 0 {
        fuzz_encoder_capacity(name, encode, data, want, short_capacity(n, selector));
    }
}

/// One full fuzz conversion for valid input (plus a sampled short-buffer check), or one
/// capacity check for invalid input.
pub fn fuzz_decoder<T: AsRef<[u8]> + ?Sized>(
    name: &str,
    decode: impl Fn(&T, &mut [u8]) -> Result<usize, Error>,
    input: &T,
    want: &Result<Vec<u8>, usize>,
    selector: usize,
    short_mask: usize,
) {
    match want {
        Ok(bytes) => {
            let n = bytes.len();
            fuzz_decoder_capacity(name, &decode, input, want, n + (selector & 1) * 17);
            if n > 0 && selector & short_mask == 0 {
                fuzz_decoder_capacity(name, &decode, input, want, short_capacity(n, selector));
            }
        }
        Err(_) => {
            let len = input.as_ref().len();
            let capacity = if len > 0 && selector & short_mask == 0 {
                short_capacity(len, selector)
            } else {
                len + (selector & 1) * 17
            };
            fuzz_decoder_capacity(name, decode, input, want, capacity);
        }
    }
}

/// Longest input for the bs58 oracle, whose quadratic conversion takes seconds at 64 KiB.
/// Longer inputs use malachite-nz's subquadratic conversion; `properties` checks that the two
/// agree across this boundary.
pub const BS58_MAX_LEN: usize = 2048;

/// The expected encoding of `data`, from bs58 or [`reference`] by length, confirmed by
/// [`residue`].
pub fn oracle_encode(data: &[u8]) -> Vec<u8> {
    let want = if data.len() > BS58_MAX_LEN {
        reference::encode(data)
    } else {
        bs58::encode(data).into_vec()
    };
    if let Some(scalar) = scalar::encode(data) {
        assert_eq!(want, scalar, "independent u128 encode oracle");
    }
    assert!(residue::matches(data, &want), "residue encode oracle");
    want
}

fn fixed_portable_encoder(len: usize) -> Option<Encode> {
    // Matrix comparison hooks no longer select fixed-size kernels.
    match len {
        32 => Some(|data, out| {
            faster_base58::internals::encode_32_portable(data.try_into().unwrap(), out)
        }),
        64 => Some(|data, out| {
            faster_base58::internals::encode_64_portable(data.try_into().unwrap(), out)
        }),
        _ => None,
    }
}

/// Checks every encoder against [`oracle_encode`] and returns the expected text.
pub fn check_encode(data: &[u8], selector: usize) -> String {
    let want = oracle_encode(data);
    assert!(want.len() <= faster_base58::Base58::bitcoin().max_encoded_len(data.len()));
    assert_eq!(
        faster_base58::Base58::bitcoin()
            .encode(data)
            .into_string()
            .as_bytes(),
        want
    );
    let sig = significant_bytes(data);
    for backend in ENCODERS {
        if backend.supports_test(data.len(), sig) {
            check_encoder(backend.name, backend.run, data, &want, selector);
        }
    }
    if let Some(encode) = fixed_portable_encoder(data.len()) {
        check_encoder("fixed-portable", encode, data, &want, selector);
    }
    String::from_utf8(want).unwrap()
}

/// Differential-fuzz every encoder whose `(min, max)` domain covers `data`.
pub fn fuzz_encode(data: &[u8], selector: usize) -> String {
    let want = oracle_encode(data);
    assert!(want.len() <= faster_base58::Base58::bitcoin().max_encoded_len(data.len()));
    if data.len() <= 256 || selector & 3 == 0 {
        assert_eq!(
            faster_base58::Base58::bitcoin()
                .encode(data)
                .into_string()
                .as_bytes(),
            want
        );
    }
    let sig = significant_bytes(data);
    for backend in ENCODERS {
        if backend.supports_fuzz(sig) {
            fuzz_encoder(backend.name, backend.run, data, &want, selector, 7);
        }
    }
    if let Some(encode) = fixed_portable_encoder(data.len()) {
        fuzz_encoder("fixed-portable", encode, data, &want, selector, 7);
    }
    String::from_utf8(want).unwrap()
}

/// Checks every encoder on `data`, then every decoder on the expected text. The expected
/// decoding is `data` itself, so no decode oracle runs.
pub fn check_round_trip(data: &[u8], selector: usize) {
    let text = check_encode(data, selector);
    check_decode_as(&text, &Ok(data.to_vec()), selector);
}

/// Fuzz-optimized round trip across all domain-eligible encoders and decoders.
pub fn fuzz_round_trip(data: &[u8], selector: usize) {
    let text = fuzz_encode(data, selector);
    fuzz_decode_as(&text, &Ok(data.to_vec()), selector);
}

/// The decoded bytes or the first invalid byte offset, from bs58 or [`reference`] by length.
/// Decoded bytes are confirmed by [`residue`].
pub fn oracle_decode_bytes(input: &[u8]) -> Result<Vec<u8>, usize> {
    let want = if input.len() > BS58_MAX_LEN {
        reference::decode(input)
    } else {
        bs58_decode(input)
    };
    if let Ok(data) = &want {
        assert!(residue::matches(data, input), "residue decode oracle");
    }
    want
}

/// bs58's result for raw bytes: the decoded bytes or the first invalid byte offset.
pub fn bs58_decode(input: &[u8]) -> Result<Vec<u8>, usize> {
    bs58::decode(input).into_vec().map_err(|error| match error {
        bs58::decode::Error::InvalidCharacter { index, .. }
        | bs58::decode::Error::NonAsciiCharacter { index } => index,
        error => panic!("unexpected bs58 error: {error:?}"),
    })
}

pub fn oracle_decode(input: &str) -> Result<Vec<u8>, usize> {
    let result = oracle_decode_bytes(input.as_bytes());
    if let Some(scalar) = scalar::decode(input) {
        assert_eq!(
            result, scalar,
            "independent u128 decode/first-invalid oracle"
        );
    }
    result
}

pub fn check_decoder<T: AsRef<[u8]> + ?Sized>(
    name: &str,
    decode: impl Fn(&T, &mut [u8]) -> Result<usize, Error>,
    input: &T,
    want: &Result<Vec<u8>, usize>,
    selector: usize,
) {
    let len = input.as_ref().len();
    let n = want.as_ref().map_or(len, Vec::len);
    for capacity in capacities(n, selector) {
        let mut storage = vec![CANARY; GUARD + capacity + GUARD];
        let result = decode(input, &mut storage[GUARD..GUARD + capacity]);
        assert!(
            storage[..GUARD].iter().all(|&x| x == CANARY),
            "{name}: prefix canary"
        );
        assert!(
            storage[GUARD + capacity..].iter().all(|&x| x == CANARY),
            "{name}: suffix canary"
        );
        match want {
            Ok(bytes) if capacity >= n => {
                assert_eq!(result, Ok(n), "{name}: {len} characters into {capacity}");
                assert_eq!(&storage[GUARD..GUARD + n], bytes, "{name}: output");
                assert!(
                    storage[GUARD + n..].iter().all(|&x| x == CANARY),
                    "{name}: wrote past result"
                );
            }
            Ok(_) => assert_eq!(result, Err(Error::BufferTooSmall), "{name}: short buffer"),
            Err(index) => {
                let index = *index;
                let invalid = Err(Error::InvalidCharacter { index });
                // Error precedence is unspecified when the buffer is also too small.
                assert!(
                    result == invalid || (capacity < len && result == Err(Error::BufferTooSmall)),
                    "{name}: {result:?}, expected invalid byte {index}, capacity {capacity}"
                );
            }
        }
    }
}

pub fn check_decode(input: &str, selector: usize) {
    check_decode_as(input, &oracle_decode(input), selector);
}

fn check_decode_as(input: &str, want: &Result<Vec<u8>, usize>, selector: usize) {
    let sig = significant_chars(input.as_bytes());
    for backend in DECODERS {
        if backend.supports_test(input.len(), sig) {
            check_decoder(backend.name, backend.run, input, want, selector);
        }
    }
    assert_eq!(
        faster_base58::Base58::bitcoin().decode(input).into_vec(),
        want.clone()
            .map_err(|index| Error::InvalidCharacter { index })
    );
}

pub fn fuzz_decode(input: &str, selector: usize) {
    fuzz_decode_as(input, &oracle_decode(input), selector);
}

pub fn fuzz_decode_as(input: &str, want: &Result<Vec<u8>, usize>, selector: usize) {
    let sig = significant_chars(input.as_bytes());
    for backend in DECODERS {
        if backend.supports_fuzz(sig) {
            fuzz_decoder(backend.name, backend.run, input, want, selector, 7);
        }
    }
    if input.len() <= 256 || selector & 3 == 0 {
        assert_eq!(
            faster_base58::Base58::bitcoin().decode(input).into_vec(),
            want.clone()
                .map_err(|index| Error::InvalidCharacter { index })
        );
    }
}

/// The public decoder on raw bytes, which need not be UTF-8, against bs58.
pub fn check_decode_bytes(input: &[u8], selector: usize) {
    let want = oracle_decode_bytes(input);
    let public = |input: &[u8], output: &mut [u8]| {
        faster_base58::Base58::bitcoin()
            .decode(input)
            .onto(output)
            .map(|bytes| bytes.len())
    };
    check_decoder("public-bytes", public, input, &want, selector);
    assert_eq!(
        faster_base58::Base58::bitcoin().decode(input).into_vec(),
        want.map_err(|index| Error::InvalidCharacter { index })
    );
}

/// Fuzz-optimized public decoder on raw bytes, which need not be UTF-8.
pub fn fuzz_decode_bytes(input: &[u8], selector: usize) {
    let want = oracle_decode_bytes(input);
    let public = |input: &[u8], output: &mut [u8]| {
        faster_base58::Base58::bitcoin()
            .decode(input)
            .onto(output)
            .map(|bytes| bytes.len())
    };
    fuzz_decoder("public-bytes", public, input, &want, selector, 7);
    if input.len() <= 256 || selector & 3 == 0 {
        assert_eq!(
            faster_base58::Base58::bitcoin().decode(input).into_vec(),
            want.map_err(|index| Error::InvalidCharacter { index })
        );
    }
}
