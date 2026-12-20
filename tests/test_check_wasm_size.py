"""Offline checks for the WASM size gate."""

import hashlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "check-wasm-size.py"


class CheckWasmSizeTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "test artifact.wasm"
        self.data = bytes(range(256)) * 4 + b"abc"
        self.path.write_bytes(self.data)

    def check_size(self, *args):
        return subprocess.run(
            [sys.executable, str(SCRIPT), str(self.path), *args],
            capture_output=True,
            text=True,
        )

    def test_at_and_below_limit(self):
        for limit in (1027, 1028):
            with self.subTest(limit=limit):
                result = self.check_size("--max-size", str(limit))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("Size: 1027 bytes", result.stdout)
                digest = hashlib.sha256(self.data).hexdigest()
                self.assertIn(f"SHA256: {digest}", result.stdout)
                self.assertIn("PASS:", result.stdout)
                self.assertEqual(result.stderr, "")

    def test_exact_overage(self):
        for flag, limit in (("--max-size", "1024"), ("--max-size-kb", "1"),
                            ("--max-size-bytes", "1024")):
            with self.subTest(flag=flag):
                result = self.check_size(flag, limit)
                self.assertEqual(result.returncode, 1)
                self.assertIn("exceeds maximum size by 3 bytes", result.stderr)
                self.assertNotIn("PASS:", result.stdout)

    def test_missing_file(self):
        self.path.unlink()
        result = self.check_size()
        self.assertEqual(result.returncode, 2)
        self.assertIn("WASM file not found", result.stderr)

    def test_negative_limits(self):
        for flag in ("--max-size", "--max-size-kb", "--max-size-bytes"):
            with self.subTest(flag=flag):
                result = self.check_size(flag, "-1")
                self.assertEqual(result.returncode, 2)
                self.assertIn("must not be negative", result.stderr)

    def test_limit_precedence(self):
        # Put the highest priority flag first to catch last-flag-wins parsing.
        args = ("--max-size-kb", "1", "--max-size", "2048")
        result = self.check_size(*args)
        self.assertEqual(result.returncode, 1)
        self.assertIn("by 3 bytes", result.stderr)
        result = self.check_size("--max-size-bytes", "1027", *args)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Maximum: 1027 bytes", result.stdout)
