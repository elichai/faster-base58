#!/usr/bin/env python3
"""Write deterministic corpus seeds; no packages or network access required."""

import argparse
from pathlib import Path

ROOT = Path(__file__).resolve().parent / "corpus"
ENCODE_MAX_BYTES = 64 * 1024 + 1
# max_encoded_len(ENCODE_MAX_BYTES), matching the Rust decode target and CI.
DECODE_MAX_BYTES = 89_502
SMALL_MAX_BYTES = 2048
LENGTHS = [
    0, 1, 6, 7, 8, 9, 10, 11, 21, 22, 23, 31, 32, 33, 63, 64, 65,
    511, 512, 513, 767, 768, 769, 1279, 1280, 1281, 1503, 1504, 1505,
    3071, 3072, 3073, 3583, 3584, 3585, 4095, 4096, 4097, 5119, 5120,
    5121, 5631, 5632, 5633, 8191, 8192, 8193, 16383, 16384, 16385,
    32767, 32768, 32769, ENCODE_MAX_BYTES - 2, ENCODE_MAX_BYTES - 1, ENCODE_MAX_BYTES,
]
DECODE_CARRY_LENGTHS = [
    44_760, 44_761, 89_492, 89_493,
    # All-z inputs cross 8192 u64 limbs at 89,500 characters, through the input cap.
    89_499, 89_500, DECODE_MAX_BYTES - 1, DECODE_MAX_BYTES,
]
UNICODE_LENGTHS = [23, 64, 769, 8193]
INVALID_UNICODE = [("two-byte", "é"), ("three-byte", "中"), ("four-byte", "🦀")]
COL_BASE = 58 ** 4
# shortcut: 22 is max_encoded_len(64).div_ceil(4); update it if fixed-width encoding changes.
FIXED_64_COLUMNS = 22
SPLIT_FALLBACKS = tuple(
    f"split-fallback-k{k}-s{s}" for k in range(2, 7) for s in range(1, k)
)
RADIX_LENGTHS = [33, 64, 65, 127, 128, 129, 255, 256, 257, 511, 512, 513,
                 8191, 8192, 8193, ENCODE_MAX_BYTES]
ALPHABET = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
# Encoder inputs whose text has runs of the zero digit `1` that cover whole leaves of the
# division tree (up to 2,560 digits for Horner leaves, 10,240 for matrix leaves), as text
# length and (start, run) pairs. Random bytes almost never encode to such runs;
# `encode_all`'s digit mutation moves and resizes them.
ZERO_RUNS = {
    "trailing-12000": (12_000, [(10_000, 2_000)]),
    "trailing-60000": (60_000, [(30_000, 30_000)]),
    "middle-15000": (15_000, [(6_000, 3_000)]),
    "middle-80000": (80_000, [(24_000, 25_000)]),
    "high-40000": (40_000, [(4, 20_000)]),
    "many-89000": (89_000, [(start, 4_000) for start in range(8_900, 89_000, 17_800)]),
}


def write_seed(target, name, data):
    path = ROOT / target / name
    if path.exists():
        if path.read_bytes() != data:
            raise ValueError(f"Existing seed has manual changes: {path}")
    else:
        path.write_bytes(data)


def split_fallback_seed(k, segment):
    """A 64-byte value with the digit that forces one split-carry fallback zero."""
    state = (k << 8) | segment
    data = bytearray(64)
    for index in range(len(data)):
        state = (state * 6364136223846793005 + 1) & ((1 << 64) - 1)
        data[index] = state >> 56
    value = int.from_bytes(data, "big")
    digits = []
    while value:
        value, digit = divmod(value, COL_BASE)
        digits.append(digit)
    digits.extend([0] * (FIXED_64_COLUMNS - len(digits)))
    digits[segment * FIXED_64_COLUMNS // k + 1] = 0
    return sum(digit * COL_BASE ** index for index, digit in enumerate(digits)).to_bytes(64, "big")


def zero_run_text(length, runs):
    """Pseudo-random nonzero digits with the given runs of `1`."""
    state, text = length, bytearray()
    for _ in range(length):
        state = (state * 6364136223846793005 + 1) & ((1 << 64) - 1)
        text.append(ALPHABET[1 + (state >> 58) % 57])
    for start, run in runs:
        text[start:start + run] = b"1" * run
    return bytes(text)


def base58_value(text):
    """Divide and conquer, so Python's subquadratic multiplication does the work."""
    if len(text) <= 64:
        value = 0
        for char in text:
            value = value * 58 + ALPHABET.index(char)
        return value
    half = len(text) // 2
    return base58_value(text[:half]) * 58 ** (len(text) - half) + base58_value(text[half:])


def main():
    for target in ["encode_all", "decode_all", "encode_small", "decode_small", "encode_full_width", "check_all", "mul_all", "decode_full_width"]:
        (ROOT / target).mkdir(parents=True, exist_ok=True)
    # Cover all 7 O(n log n) encoders at 256 KiB and 1 MiB, plus carry/sparse/leading-zero/nonperiodic.
    for label, raw in [("dense", b"\x00\xa5"), ("carry", b"\x03\xff"), ("sparse", b"\x03\x00"),
                       ("nonperiodic-owned", b"\xc0\x01\x02"),
                       ("leading-zeros", b"\x23\xa5"), ("leading-zeros-owned", b"\xa3\xa5")]:
        write_seed("encode_full_width", label, raw)
    for control in [*range(1, 7), *range(0x80, 0x87)]:
        write_seed("encode_full_width", f"mode-{control}", bytes([control, 1, 2]))
    # These decode to exactly 32/64 bytes and select the matching into_array arm.
    write_seed("decode_all", "array-exact-32", b"1" * 29 + b"3111")
    write_seed("decode_all", "array-exact-64", b"1" * 61 + b"2111")
    for target in ["encode_full_width", "decode_full_width"]:
        write_seed(target, "nonperiodic", b"\x40\x01\x02")
    # Cover all 5 O(n log n) decoders at 128 KiB and 2 MiB, plus leading-zero/nonperiodic modes.
    # Vary payload bytes across control values so seed replay exercises exact/slack/short buffers
    # and all invalid-byte values.
    for control in [*range(5), 0x20, *range(0x80, 0x85), 0xE0]:
        write_seed("decode_full_width", f"mode-{control}", bytes([control, 1, control ^ 2]))
    for length in [0, 1, 2, 4, 21, 28, 32, 60, 64, 512, 1536, 8193]:
        for label, raw in [("zeros", bytes(length)),
                           ("pattern", bytes((i * 73 + 1) % 256 for i in range(length)))]:
            write_seed("check_all", f"{label}-{length}", raw)
    for label, raw in [
        ("empty", b""),
        ("small", b"\x00\x80" + b"\xff" * 16),
        ("square-max", b"\x15\x80" + b"\xff" * 256),
        ("karatsuba", b"\x04\x80" + bytes((i * 73 + 1) % 256 for i in range(512))),
        ("unbalanced", b"\x01\x20" + b"\xff" * 1024),
        ("split", b"\x0d\x80" + b"\xff" * 512),
        ("portable-wrapped", b"\x27\x80" + b"\xff" * 512),
        ("prepared-wrapped", b"\x45\x80" + b"\xff" * 64),
        ("ifma-band", b"\x05\x80" + bytes((i * 37 + 5) % 256 for i in range(2048))),
        ("ntt-large", b"\x65\x80" + bytes((i * 53 + 3) % 256 for i in range(8192))),
    ]:
        write_seed("mul_all", label, raw)
    for k in range(2, 7):
        for segment in range(1, k):
            write_seed("encode_all", f"split-fallback-k{k}-s{segment}", split_fallback_seed(k, segment))
    for length in RADIX_LENGTHS:
        for label, data in [
            ("power", b"\x01" + bytes(length - 1)),
            ("sparse", b"\x01" + bytes(length - 2) + b"\x01"),
        ]:
            write_seed("encode_all", f"radix-{label}-{length}", data)
            if length <= SMALL_MAX_BYTES:
                write_seed("encode_small", f"radix-{label}-{length}", data)
    for length in LENGTHS:
        patterned = bytes((i * 73 + 1) % 256 for i in range(length))
        for label, data in [
            ("pattern", patterned),
            ("zeros", bytes(length)),
            ("carry", b"\xff" * length),
        ]:
            write_seed("encode_all", f"{label}-{length}", data)
            if length <= SMALL_MAX_BYTES:
                write_seed("encode_small", f"{label}-{length}", data)
        for label, data in [
            ("carry", b"z" * length),
            ("zeros", b"1" * length),
            ("malformed", b"1" * (length // 2) + b"0\xff\x00" + b"z" * (length // 2)),
        ]:
            write_seed("decode_all", f"{label}-{length}", data)
            if length <= SMALL_MAX_BYTES:
                write_seed("decode_small", f"{label}-{length}", data)
    for length in DECODE_CARRY_LENGTHS:
        write_seed("decode_all", f"ntt-carry-{length}", b"z" * length)
    for name, (length, runs) in ZERO_RUNS.items():
        value = base58_value(zero_run_text(length, runs))
        write_seed("encode_all", f"zero-run-{name}", value.to_bytes((value.bit_length() + 7) // 8, "big"))
    for length in UNICODE_LENGTHS:
        for label, char in INVALID_UNICODE:
            bad = char.encode("utf-8")
            valid_length = length - len(bad)
            for where, position in [("middle", valid_length // 2), ("end", valid_length)]:
                data = b"2" * position + bad + b"z" * (valid_length - position)
                name = f"unicode-{label}-{where}-{length}"
                write_seed("decode_all", name, data)
                if length <= SMALL_MAX_BYTES:
                    write_seed("decode_small", name, data)
    # Exercise malformed positions above 255.
    late = bytearray(1024)
    late[1021] = 1
    for target in ["encode_all", "decode_all", "encode_small", "decode_small"]:
        write_seed(target, "selector-late-1024", bytes(late))
    count = (
        len(LENGTHS) * 6
        + len(DECODE_CARRY_LENGTHS)
        + len(ZERO_RUNS)
        + sum(n <= SMALL_MAX_BYTES for n in LENGTHS) * 6
        + len(UNICODE_LENGTHS) * len(INVALID_UNICODE) * 2
        + sum(n <= SMALL_MAX_BYTES for n in UNICODE_LENGTHS) * len(INVALID_UNICODE) * 2
        + 2 * (len(RADIX_LENGTHS) + sum(n <= SMALL_MAX_BYTES for n in RADIX_LENGTHS))
        + 73 + len(SPLIT_FALLBACKS)
    )
    print(f"Prepared {count} deterministic seeds in {ROOT}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT,
                        help="Write additive seeds under this root; existing differing files fail.")
    ROOT = parser.parse_args().output
    main()
