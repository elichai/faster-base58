"""Regression checks for boundary seeds and preservation of manual corpus edits."""

from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

import seed_corpus


class SeedCorpusTests(unittest.TestCase):
    def test_check_and_large_decode_seeds_and_nonperiodic_modes(self):
        with TemporaryDirectory() as directory:
            previous = seed_corpus.ROOT
            seed_corpus.ROOT = root = Path(directory)
            try:
                with redirect_stdout(StringIO()):
                    seed_corpus.main()
            finally:
                seed_corpus.ROOT = previous
            check = list((root / "check_all").iterdir())
            self.assertTrue(any(path.read_bytes() == b"" for path in check))
            self.assertTrue(any(len(path.read_bytes()) == 8193 for path in check))
            # Without a version, these payloads plus the checksum form fixed-size frames.
            for frame in [32, 64]:
                self.assertTrue(any(path.read_bytes() == bytes(frame - 4) for path in check))
            # Exercise x86 checked decoding's medium Karatsuba/Matrix dispatch band.
            medium = (root / "check_all" / "pattern-1536").read_bytes()
            self.assertEqual(len(medium), 1536)
            self.assertNotEqual(medium[0], 0)
            for target in ["encode_full_width", "encode_radix_full_width", "decode_full_width"]:
                raw = (root / target / "nonperiodic").read_bytes()
                self.assertGreater(len(raw), 1)
                self.assertTrue(raw[0] & 0x40)
            decode = [path.read_bytes() for path in (root / "decode_full_width").iterdir()]
            self.assertTrue(any(raw and raw[0] & 0x80 for raw in decode))
            self.assertTrue(any(raw and not raw[0] & 0x80 for raw in decode))
            for control in [*range(5), 0x20, *range(0x80, 0x85), 0xE0]:
                self.assertIn(bytes([control, 1, 2]), decode)
            owned = (root / "encode_radix_full_width" / "nonperiodic-owned").read_bytes()
            self.assertEqual(owned[0] & 0xC0, 0xC0)
            self.assertEqual(
                (root / "encode_radix_full_width" / "native-owned").read_bytes()[0] & 0x9F,
                0x81,
            )
            self.assertEqual(
                (root / "encode_radix_full_width" / "portable-owned").read_bytes()[0] & 0x9F,
                0x82,
            )
            for width in [32, 64]:
                text = (root / "decode_all" / f"array-exact-{width}").read_bytes()
                zeros = len(text) - len(text.lstrip(b"1"))
                value = seed_corpus.base58_value(text)
                self.assertEqual(zeros + (value.bit_length() + 7) // 8, width)

    def test_radix_seeds_cover_zero_subtrees_and_sparse_carries(self):
        with TemporaryDirectory() as directory:
            previous = seed_corpus.ROOT
            seed_corpus.ROOT = root = Path(directory)
            output = StringIO()
            try:
                with redirect_stdout(output):
                    seed_corpus.main()
            finally:
                seed_corpus.ROOT = previous
            count = sum(path.is_file() for path in root.rglob("*"))
            self.assertIn(f"Prepared {count} deterministic seeds", output.getvalue())
            for length in [33, 65, 129, 65_537]:
                power = (root / "encode_all" / f"radix-power-{length}").read_bytes()
                sparse = (root / "encode_all" / f"radix-sparse-{length}").read_bytes()
                self.assertEqual(power, b"\x01" + bytes(length - 1))
                self.assertEqual(sparse, b"\x01" + bytes(length - 2) + b"\x01")
                if length <= 2048:
                    self.assertEqual((root / "encode_small" / f"radix-power-{length}").read_bytes(), power)
                    self.assertEqual((root / "encode_small" / f"radix-sparse-{length}").read_bytes(), sparse)

    def test_unicode_seeds_cover_late_byte_indices_and_preserve_budget(self):
        with TemporaryDirectory() as directory:
            previous = seed_corpus.ROOT
            seed_corpus.ROOT = root = Path(directory)
            try:
                with redirect_stdout(StringIO()):
                    seed_corpus.main()
            finally:
                seed_corpus.ROOT = previous
            for length in seed_corpus.UNICODE_LENGTHS:
                for label, char in seed_corpus.INVALID_UNICODE:
                    for where in ["middle", "end"]:
                        data = (root / "decode_all" / f"unicode-{label}-{where}-{length}").read_bytes()
                        self.assertEqual(len(data), length)
                        self.assertLessEqual(len(data), seed_corpus.DECODE_MAX_BYTES)
                        self.assertEqual(data.decode("utf-8").count(char), 1)
                        index = data.index(char.encode("utf-8"))
                        valid = length - len(char.encode("utf-8"))
                        self.assertEqual(index, valid // 2 if where == "middle" else valid)
                        if length == 8193:
                            self.assertGreater(index, 255)
            late = (root / "decode_all" / "selector-late-1024").read_bytes()
            self.assertEqual(late[:4], b"\0" * 4)
            self.assertEqual(late[1021:], b"\1\0\0")

    def test_carry_seeds_cross_limb_boundary_and_cover_encode_budget(self):
        # n copies of z represent exactly 58**n - 1. These straddle 8192 u64 limbs.
        self.assertLessEqual((58**89_499 - 1).bit_length(), 8192 * 64)
        self.assertGreater((58**89_500 - 1).bit_length(), 8192 * 64)
        # 65,537 all-ff bytes require 89,502 digits, not 89,501.
        value = (1 << (65_537 * 8)) - 1
        self.assertGreaterEqual(value, 58**89_501)
        self.assertLess(value, 58**89_502)
        with TemporaryDirectory() as directory:
            previous = seed_corpus.ROOT
            seed_corpus.ROOT = root = Path(directory)
            try:
                with redirect_stdout(StringIO()):
                    seed_corpus.main()
            finally:
                seed_corpus.ROOT = previous
            # Keep the old named seeds as well as both sides of the new boundary.
            for length in (44_760, 44_761, 89_492, 89_493, 89_499, 89_500, 89_501, 89_502):
                with self.subTest(length=length):
                    self.assertEqual(
                        (root / "decode_all" / f"ntt-carry-{length}").read_bytes(),
                        b"z" * length,
                    )
            self.assertEqual(
                (root / "encode_all" / "carry-65537").read_bytes(), b"\xff" * 65_537,
            )
            self.assertEqual((root / "encode_full_width" / "dense").read_bytes(), b"\x00\xa5")
            self.assertEqual((root / "encode_full_width" / "leading-zeros").read_bytes(), b"\x80\x01\x02")
            for index in range(1, 8):
                expected = bytes([((index % 6) << 3) | index, 1, 2])
                self.assertEqual((root / "encode_full_width" / f"mode-{index}").read_bytes(), expected)
            for name, raw in [("dense", b"\x00\xa5"), ("carry", b"\x00\xff"), ("sparse", b"\x00\x00"),
                              ("native", b"\x01\xa5"), ("portable", b"\x02\xa5"),
                              ("native-owned", b"\x81\xa5"), ("portable-owned", b"\x82\xa5"),
                              ("leading-zeros", b"\x21\xa5"), ("leading-zeros-owned", b"\xa1\xa5")]:
                self.assertEqual((root / "encode_radix_full_width" / name).read_bytes(), raw)

    def test_zero_run_seeds_encode_to_runs_of_ones(self):
        self.assertEqual(seed_corpus.base58_value(b"21"), 58)
        self.assertEqual(seed_corpus.base58_value(b"2" + b"1" * 99), 58**99)
        self.assertEqual(seed_corpus.base58_value(b"z" * 100), 58**100 - 1)
        with TemporaryDirectory() as directory:
            previous = seed_corpus.ROOT
            seed_corpus.ROOT = root = Path(directory)
            try:
                with redirect_stdout(StringIO()):
                    seed_corpus.main()
            finally:
                seed_corpus.ROOT = previous
            for name, (length, runs) in seed_corpus.ZERO_RUNS.items():
                with self.subTest(name=name):
                    text = seed_corpus.zero_run_text(length, runs)
                    data = (root / "encode_all" / f"zero-run-{name}").read_bytes()
                    self.assertEqual(seed_corpus.base58_value(text), int.from_bytes(data, "big"))
                    self.assertEqual(len(text), length)
                    self.assertLessEqual(len(data), seed_corpus.ENCODE_MAX_BYTES)
                    self.assertNotEqual(text[0], ord("1"))
                    self.assertNotEqual(data[0], 0)
                    self.assertEqual(text.count(b"1"), sum(run for _, run in runs))
                    for start, run in runs:
                        self.assertEqual(text[start:start + run], b"1" * run)
                    # Trailing zero digits: exact multiples of a power of 58.
                    zeros = length - len(text.rstrip(b"1"))
                    value = int.from_bytes(data, "big")
                    self.assertEqual(value % 58**zeros, 0)
                    self.assertNotEqual(value % 58 ** (zeros + 1), 0)

    def test_split_carry_fallback_seeds_are_64_byte_inputs(self):
        with TemporaryDirectory() as directory:
            previous = seed_corpus.ROOT
            seed_corpus.ROOT = root = Path(directory)
            try:
                with redirect_stdout(StringIO()):
                    seed_corpus.main()
            finally:
                seed_corpus.ROOT = previous
            self.assertEqual(len(seed_corpus.SPLIT_FALLBACKS), 15)
            for name in seed_corpus.SPLIT_FALLBACKS:
                with self.subTest(name=name):
                    self.assertEqual(len((root / "encode_all" / name).read_bytes()), 64)

    def test_existing_seed_edits_are_rejected(self):
        with TemporaryDirectory() as directory:
            previous = seed_corpus.ROOT
            seed_corpus.ROOT = root = Path(directory)
            (root / "encode_all").mkdir()
            seed = root / "encode_all" / "edited-seed"
            seed.write_bytes(b"manual edit")
            try:
                with self.assertRaisesRegex(ValueError, "manual changes"):
                    seed_corpus.write_seed("encode_all", "edited-seed", b"expected")
                self.assertEqual(seed.read_bytes(), b"manual edit")
            finally:
                seed_corpus.ROOT = previous

    def test_existing_seed_edits_are_rejected_with_python_optimization(self):
        result = subprocess.run(
            [sys.executable, "-O", str(Path(__file__).resolve()),
             "SeedCorpusTests.test_existing_seed_edits_are_rejected"],
            check=False, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
